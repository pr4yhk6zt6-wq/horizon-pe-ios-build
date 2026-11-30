//! Horizon: Metal's compiled pipelines kept on disk between runs.
//!
//! Metal keeps a cache of the pipeline states an app compiled and accelerates
//! creation with it after the first run, but a phone that is killed between
//! runs starts over, and a shader pack's pipelines take seconds of a phone's
//! start. `instance_descriptor` names one file with [`set_file`]. A device
//! opened after that reads the file into an `MTLBinaryArchive`
//! (`AdapterShared::pipeline_archive`), every render and compute pipeline made
//! from then on is looked up in it and added to it, and [`save`] writes the
//! archive back for the next run.
//!
//! A pipeline the archive does not hold compiles as usual and only costs the
//! lookup, so a file another OS or Xcode wrote, or a corrupt one, breaks
//! nothing: the device refuses it, and the next [`save`] writes over it. The
//! archive is guarded by a lock, for pipelines are made on the render thread
//! and on the shader-pack thread at once; [`save`] serializes it under the
//! same lock, and the file is written beside itself and renamed over, so a run
//! killed while it writes leaves the last whole file.

use alloc::{
    string::String,
    sync::{Arc, Weak},
    vec::Vec,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSError, NSURL};
use objc2_metal::{
    MTLBinaryArchive, MTLBinaryArchiveDescriptor, MTLComputePipelineDescriptor, MTLDevice,
    MTLGPUFamily, MTLRenderPipelineDescriptor,
};

/// An `MTLBinaryArchive` the device opened with.
///
/// objc2-metal does not declare the protocol `Send` and `Sync`, though Metal
/// keeps binary archives thread-safe like the rest of its objects, and Horizon
/// touches one only under a lock (below): creation looks it up and adds to it
/// on the render thread and on the shader-pack thread, and [`save`] serializes
/// it under the same lock.
#[derive(Clone, Debug)]
pub(super) struct Archive(Retained<ProtocolObject<dyn MTLBinaryArchive>>);

unsafe impl Send for Archive {}
unsafe impl Sync for Archive {}

impl Archive {
    fn get(&self) -> &ProtocolObject<dyn MTLBinaryArchive> {
        &self.0
    }
}

/// Past this the file is not read: Horizon's archives hold a few megabytes.
pub const MAX_BYTES: usize = 64 << 20;

static FILE: OnceLock<PathBuf> = OnceLock::new();

/// Keep the pipelines Metal compiles in `path` for the rest of the run. Only
/// the first call counts; without one, devices open with no archive, as before.
pub fn set_file(path: PathBuf) {
    let _ = FILE.set(path);
}

/// The file named with [`set_file`].
fn file() -> Option<&'static PathBuf> {
    FILE.get()
}

/// The open devices with a pipeline archive, for [`save`].
static DEVICES: Mutex<Vec<Weak<super::AdapterShared>>> = Mutex::new(Vec::new());

/// A device was opened with a pipeline archive: [`save`] writes what it holds.
pub(super) fn register(shared: &Arc<super::AdapterShared>) {
    let mut devices = DEVICES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    devices.retain(|device| device.strong_count() > 0);
    devices.push(Arc::downgrade(shared));
}

/// Whether `device` keeps binary archives: Metal 3, an Apple3 GPU, or a Mac2
/// (https://developer.apple.com/metal/Metal-Feature-Set-Tables.pdf#page=4).
/// A13 and every iPhone and iPad this runs on but the oldest keep them.
fn keeps_binary_archives(device: &ProtocolObject<dyn MTLDevice>) -> bool {
    device.supportsFamily(MTLGPUFamily::Metal3)
        || device.supportsFamily(MTLGPUFamily::Apple3)
        || device.supportsFamily(MTLGPUFamily::Mac2)
}

/// The pipeline archive `device` reads from the file [`set_file`], or none:
/// without a file, a device that keeps no binary archives, or a file the device
/// would not read.
pub(super) fn load(device: &ProtocolObject<dyn MTLDevice>) -> Option<Archive> {
    autoreleasepool(|_| {
        if !keeps_binary_archives(device) {
            return None;
        }
        let path = file()?;
        let len = fs::metadata(path).ok()?.len();
        if len == 0 || len as usize > MAX_BYTES {
            return None;
        }
        let descriptor = MTLBinaryArchiveDescriptor::new();
        let url = url_for(path);
        descriptor.setUrl(Some(&url));
        match device.newBinaryArchiveWithDescriptor_error(&descriptor) {
            Ok(archive) => {
                log::info!(
                    "Metal pipeline cache {}: {} bytes of compiled pipelines read back",
                    path.display(),
                    len
                );
                Some(Archive(archive))
            }
            Err(error) => {
                log::warn!(
                    "Metal pipeline cache {}: the device would not read it ({error:?}); starting over",
                    path.display()
                );
                None
            }
        }
    })
}

/// The newest open device with a pipeline archive, for [`save`].
fn latest() -> Option<Arc<super::AdapterShared>> {
    DEVICES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .rev()
        .find_map(|device| device.upgrade())
}

/// Write what the newest open device's archive holds to the file named with
/// [`set_file`]. Nothing without a file, a device, or a pipeline added since
/// the last save.
pub fn save() {
    let Some(shared) = latest() else {
        return;
    };
    if !shared
        .pipeline_archive_dirty
        .swap(false, std::sync::atomic::Ordering::Relaxed)
    {
        return;
    }
    let archive = shared.pipeline_archive.lock();
    let Some(archive) = archive.as_ref() else {
        return;
    };
    if let Err(error) = write(archive.get()) {
        log::warn!("Metal pipeline cache: {error}");
    }
}

/// Write `archive` to the file: serialized beside it and renamed over, so a run
/// killed while it writes leaves the last whole file.
fn write(archive: &ProtocolObject<dyn MTLBinaryArchive>) -> Result<(), String> {
    let Some(path) = file() else {
        return Ok(());
    };
    autoreleasepool(|_| {
        let partial = path.with_extension("partial");
        let url = url_for(&partial);
        match archive.serializeToURL_error(&url) {
            Ok(()) => fs::rename(&partial, path).map_err(|error| format!("rename: {error}")),
            Err(error) => {
                let _ = fs::remove_file(&partial);
                Err(format!("serialize: {error:?}"))
            }
        }
    })
}

/// `NSURL::fileURLWithPath_isDirectory` for `path`.
fn url_for(path: &Path) -> Retained<NSURL> {
    let ns_path = objc2_foundation::NSString::from_str(&path.to_string_lossy());
    NSURL::fileURLWithPath_isDirectory(&ns_path, false)
}

/// `-[MTLRenderPipelineDescriptor addToBinaryArchive:error:]`, which objc2-metal
/// does not declare: the archive keeps what went into it, for the next run.
fn add_to_binary_archive(
    archive: &ProtocolObject<dyn MTLBinaryArchive>,
    descriptor: &impl objc2::Message,
) -> bool {
    let added: Result<(), Retained<NSError>> =
        unsafe { objc2::msg_send![archive, addToBinaryArchive: descriptor, error: _] };
    match added {
        Ok(()) => true,
        Err(error) => {
            log::warn!("Metal pipeline cache: a pipeline was not added to it ({error:?})");
            false
        }
    }
}

/// A copy of the archive the device opened with, to hand to a descriptor's
/// `setBinaryArchives`: creation looks the pipeline up in it.
pub(super) fn pipeline_archive(shared: &super::AdapterShared) -> Option<Archive> {
    shared.pipeline_archive.lock().clone()
}

/// `descriptor.binaryArchives` holds the device's archive, when it has one.
pub(super) fn prepare(descriptor: &MTLRenderPipelineDescriptor, archive: &Option<Archive>) {
    let Some(archive) = archive.as_ref() else {
        return;
    };
    let archives = objc2_foundation::NSArray::from_retained_slice(&[archive.0.clone()]);
    descriptor.setBinaryArchives(Some(&archives));
}

/// The pipeline `descriptor` made was added to the device's archive, so the
/// next run compiles it no more.
pub(super) fn record_render(
    shared: &super::AdapterShared,
    descriptor: &MTLRenderPipelineDescriptor,
) {
    let archive = shared.pipeline_archive.lock();
    let Some(archive) = archive.as_ref() else {
        return;
    };
    if add_to_binary_archive(archive.get(), descriptor) {
        shared
            .pipeline_archive_dirty
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// `descriptor.binaryArchives` holds the device's archive, when it has one.
pub(super) fn prepare_compute(
    descriptor: &MTLComputePipelineDescriptor,
    archive: &Option<Archive>,
) {
    let Some(archive) = archive.as_ref() else {
        return;
    };
    let archives = objc2_foundation::NSArray::from_retained_slice(&[archive.0.clone()]);
    descriptor.setBinaryArchives(Some(&archives));
}

/// The pipeline `descriptor` made was added to the device's archive, so the
/// next run compiles it no more.
pub(super) fn record_compute(
    shared: &super::AdapterShared,
    descriptor: &MTLComputePipelineDescriptor,
) {
    let archive = shared.pipeline_archive.lock();
    let Some(archive) = archive.as_ref() else {
        return;
    };
    if add_to_binary_archive(archive.get(), descriptor) {
        shared
            .pipeline_archive_dirty
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file the run names is the file it keeps: only the first call counts, as the
    /// descriptor names one file and a later call has no one to rename.
    #[test]
    fn the_first_file_named_stays() {
        set_file(PathBuf::from("/tmp/horizon-metal-pipelines.bin"));
        assert_eq!(
            file().map(|path| path.as_path()),
            Some(Path::new("/tmp/horizon-metal-pipelines.bin"))
        );
    }

    /// The URL the archive reads from and writes to names the file.
    #[test]
    fn a_url_names_the_file() {
        let name = objc2_foundation::NSString::from_str("/tmp/horizon-metal-pipelines.bin");
        let url = url_for(Path::new("/tmp/horizon-metal-pipelines.bin"));
        let expected = NSURL::fileURLWithPath_isDirectory(&name, false);
        assert_eq!(url.path(), expected.path());
    }

    /// Nothing has written where no device has a pipeline archive: without a device, a
    /// save has nowhere to read from and does nothing.
    #[test]
    fn without_a_device_nothing_saves() {
        assert!(latest().is_none());
    }
}
