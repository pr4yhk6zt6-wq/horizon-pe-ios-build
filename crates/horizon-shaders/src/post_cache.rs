//! The translated pack on the disk between runs (`cache/shaderpacks/<pack>-<hash>.hpost`).
//!
//! Enabling an Iris pack reads its zip and translates every stage file again on every world
//! join and every app start — seconds of the pack thread on a phone, most of it the GLSL to
//! WGSL translation. `load_post`'s output is plain data, so it keeps: a run translates and
//! saves, the next one loads and skips the translation. The key covers everything the output
//! hangs on, so a changed pack, option, game or translator is a miss, never a stale pack.
//! A miss or a file that doesn't read falls back to the ordinary path and the caller logs
//! it: a cache that doesn't work costs the time it used to, nothing more.

use crate::post::Post;
use bincode::config::Options as _;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufReader, BufWriter, Read as _, Write as _},
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Bumped whenever the translation's output could change: the translator, naga, or `Post`'s
/// own shape. A bump is a cache miss, never a break.
pub const TRANSLATOR_VERSION: u32 = 1;

/// Every cache file starts with it: a file without it is not one of ours, and none of it
/// parses.
const MAGIC: [u8; 8] = *b"HZPOST1\n";

/// The room the cache takes; files go, oldest first, when a save has the folder over it.
const CACHE_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// What the translated output hangs on, beside the pack's own bytes.
#[derive(Clone)]
pub struct CacheKey {
    /// The pack's name, as the logs and the Shader Packs page know it.
    pub pack: String,
    /// The pack's bytes' fingerprint (`native_shaders::fingerprint` in the game).
    pub fingerprint: String,
    /// The dimension folder the programs came from (`world0`...).
    pub folder: String,
    /// The profile and the option values the player picked, and `HORIZON_SHADER_OPTIONS`,
    /// as text — the inputs `picked_values` consumed.
    pub options: String,
    /// The game-set macros, as text.
    pub macros: String,
    /// The game's inputs to the translator (`GameInputs`), as text.
    pub inputs: String,
    /// The game's version: the game changes what it asks the translator for.
    pub horizon: String,
    /// The pack API the translation ran for (`0.1`, `0.2`, `shaders`).
    pub api: String,
}

impl CacheKey {
    /// The cache file's name: `<pack>-<hash>.hpost`.
    pub fn file_name(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(b"horizon post cache");
        hash.update(TRANSLATOR_VERSION.to_le_bytes());
        for part in [
            &self.pack,
            &self.fingerprint,
            &self.folder,
            &self.options,
            &self.macros,
            &self.inputs,
            &self.horizon,
            &self.api,
        ] {
            hash.update([0]);
            hash.update(part.as_bytes());
        }
        let hash = hash.finalize();
        let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        format!("{}-{hex}.hpost", cache_stem(&self.pack))
    }
}

/// A pack's name as a cache file keeps it: letters, numbers, `_` and `-`, the rest `_`, at
/// most 48 of them. The game lists a pack's files by the same name.
pub fn cache_stem(pack: &str) -> String {
    pack.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect()
}

/// The folder the cache keeps its files in, under the game home.
fn folder(home: &Path) -> PathBuf {
    home.join("cache").join("shaderpacks")
}

/// The pack's translation from an earlier run, when the cache has it. A file that isn't
/// ours, is past its size, or half reads is a miss, never a break: nothing past the header
/// parses until the size and the header say the file is one of ours, and the parse itself
/// stays within the file's room, so corrupt bytes cost a miss and no more.
pub fn load_post_cache(home: &Path, key: &CacheKey) -> Result<Post, String> {
    let path = folder(home).join(key.file_name());
    let file = fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let len = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    if len as u128 > CACHE_MAX_BYTES as u128 * 2 {
        return Err(format!(
            "{}: {len} bytes is past what a pack's cache may take",
            path.display()
        ));
    }
    let mut reader = BufReader::new(file);
    let mut magic = [0; MAGIC.len()];
    reader
        .read_exact(&mut magic)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if magic != MAGIC {
        return Err(format!("{}: not a Horizon cache file", path.display()));
    }
    let post: Post = bincode::options()
        .with_limit(CACHE_MAX_BYTES * 2)
        .deserialize_from(reader)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(post)
}

/// Keeps the pack's translation for the next run: written beside itself and renamed over,
/// so a run killed while it writes leaves the last whole file.
pub fn save_post_cache(home: &Path, key: &CacheKey, post: &Post) -> Result<(), String> {
    let dir = folder(home);
    let name = key.file_name();
    let partial = dir.join(format!("{name}.partial"));
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let write = || -> Result<(), String> {
        let file = fs::File::create(&partial).map_err(|e| format!("{}: {e}", partial.display()))?;
        let mut writer = BufWriter::new(file);
        writer
            .write_all(&MAGIC)
            .map_err(|e| format!("{}: {e}", partial.display()))?;
        bincode::options()
            .with_limit(CACHE_MAX_BYTES * 2)
            .serialize_into(&mut writer, post)
            .map_err(|e| format!("{}: {e}", partial.display()))?;
        fs::rename(&partial, dir.join(&name)).map_err(|e| format!("{}: {e}", partial.display()))?;
        Ok(())
    };
    let saved = write();
    if saved.is_err() {
        let _ = fs::remove_file(&partial);
    }
    saved
}

/// Forgets cache files of packs no longer installed, and keeps the folder under
/// [`CACHE_MAX_BYTES`], oldest first. A folder that isn't there is fine.
pub fn prune_post_cache(home: &Path, installed: &[String]) {
    let _ = prune_under(&folder(home), installed, CACHE_MAX_BYTES);
}

fn prune_under(dir: &Path, installed: &[String], max: u64) -> io::Result<()> {
    let stems: Vec<String> = installed.iter().map(|p| cache_stem(p)).collect();
    let mut files: Vec<(PathBuf, SystemTime, u64, String)> = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".hpost") {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(m) if m.is_file() => m,
            _ => continue,
        };
        // A pack no longer installed loses its file now; the rest race for the room.
        let ours = stems.iter().any(|stem| {
            !stem.is_empty()
                && name.starts_with(stem.as_str())
                && name[stem.len()..].starts_with('-')
        });
        if !ours {
            let _ = fs::remove_file(entry.path());
            continue;
        }
        files.push((
            entry.path(),
            metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            metadata.len(),
            name,
        ));
    }
    // Oldest first; a tie (a clock with coarse ticks) goes by name, so it stays deterministic.
    files.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.3.cmp(&b.3)));
    let mut total: u64 = files.iter().map(|f| f.2).sum();
    for file in files {
        if total <= max {
            break;
        }
        if fs::remove_file(&file.0).is_ok() {
            total = total.saturating_sub(file.2);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Format};
    use crate::custom::Custom;
    use crate::post::{
        BufferObject, CustomImage, Group, ImageSize, Post, PostProgram, ShadowCulling, Skipped,
        TRANSLUCENT_BLEND,
    };
    use crate::textures::{CustomTexture, Dim, Texels, Texture, TextureSource};
    use crate::translate::{ComputeProgram, Interface, Program};
    use std::collections::BTreeMap;

    fn key(pack: &str) -> CacheKey {
        CacheKey {
            pack: pack.to_owned(),
            fingerprint: "fingerprint".to_owned(),
            folder: "world0".to_owned(),
            options: "profile=LOW".to_owned(),
            macros: "Macros(…)".to_owned(),
            inputs: "GameInputs { … }".to_owned(),
            horizon: "0.1.0".to_owned(),
            api: "shaders".to_owned(),
        }
    }

    fn an_interface() -> Interface {
        Interface {
            uniform_size: 128,
            uniforms: Vec::new(),
            initial_values: vec![0; 128],
            samplers: Vec::new(),
            outputs: vec![0],
            draw: false,
            alpha_cut: Some(0.5),
            images: Vec::new(),
            buffers: Vec::new(),
            prepass_uv: None,
        }
    }

    fn a_post() -> Post {
        Post {
            folder: "world0".to_owned(),
            programs: vec![PostProgram {
                name: "composite".to_owned(),
                group: Group::Composite,
                program: Some(Program {
                    vertex: naga::Module::default(),
                    fragment: naga::Module::default(),
                    interface: an_interface(),
                    notes: Vec::new(),
                }),
                buffers: vec![0],
                flips: vec![(0, true)],
                blend: Some(TRANSLUCENT_BLEND),
                vanilla_sky_blends: false,
                buffer_blends: vec![(1, None)],
                mipmaps: 1,
                compute: vec![(
                    "composite_c".to_owned(),
                    ComputeProgram {
                        module: naga::Module::default(),
                        interface: an_interface(),
                        notes: Vec::new(),
                        work_groups: Some([4, 1, 1]),
                        work_groups_render: [0.0; 2],
                    },
                )],
                geometry_triangles: 0,
                scale: [1.0, 0.0, 0.0],
            }],
            deferred_pre: vec![(1, false)],
            composite_pre: Vec::new(),
            terrain: None,
            terrain_cutout: None,
            water: None,
            terrain_undrawn: false,
            water_undrawn: false,
            sky: None,
            sky_textured: None,
            entities: None,
            block: None,
            block_translucent: None,
            entities_translucent: None,
            particles: None,
            particles_translucent: None,
            beacon_beam: None,
            damaged_block: None,
            clouds: None,
            lines: None,
            weather: None,
            hand: None,
            hand_water: None,
            clouds_off: false,
            shadow_pass: true,
            shadow: None,
            shadow_water: None,
            shadow_water_plain: None,
            shadow_entities: None,
            shadow_block: None,
            shadow_only_player: false,
            shadow_only_lit_blocks: false,
            shadow_comp: Vec::new(),
            translucent_late: false,
            particles_late: false,
            custom: Custom::default(),
            textures: vec![CustomTexture {
                stage: "gbuffers".to_owned(),
                name: "noisetex".to_owned(),
                source: TextureSource::Image(Texture {
                    dim: Dim::D2,
                    size: [2, 2, 1],
                    format: Format::RGBA8,
                    texels: Texels::Float(vec![0.5; 16]),
                    blur: true,
                    clamp: true,
                    raw: false,
                }),
            }],
            sizes: std::array::from_fn(|_| None),
            shadow_colors: 2,
            buffer_objects: BTreeMap::from([(0, BufferObject::Bytes(1024))]),
            images: vec![CustomImage {
                name: "colorimg4".to_owned(),
                sampler: Some("water".to_owned()),
                format: Format::RGBA8,
                qualifier: "rgba8".to_owned(),
                size: ImageSize::Absolute([2, 2]),
                clear: false,
            }],
            shadow_culling: ShadowCulling::On,
            config: Config::default(),
            notes: vec!["a note".to_owned()],
            skipped: vec![Skipped {
                name: "composite2".to_owned(),
                reasons: vec!["composite2.fsh:3: no such function".to_owned()],
            }],
        }
    }

    #[test]
    fn the_file_name_hangs_on_every_key_part() {
        let base = key("Complementary");
        let parts = [
            key("BSL"),
            CacheKey {
                fingerprint: "other".to_owned(),
                ..base.clone()
            },
            CacheKey {
                folder: "world-1".to_owned(),
                ..base.clone()
            },
            CacheKey {
                options: "profile=HIGH".to_owned(),
                ..base.clone()
            },
            CacheKey {
                macros: "other".to_owned(),
                ..base.clone()
            },
            CacheKey {
                inputs: "other".to_owned(),
                ..base.clone()
            },
            CacheKey {
                horizon: "0.2.0".to_owned(),
                ..base.clone()
            },
            CacheKey {
                api: "0.2".to_owned(),
                ..base.clone()
            },
        ];
        for part in parts {
            assert_ne!(base.file_name(), part.file_name(), "{}", part.pack);
        }
        // The same key names the same file, whatever the pack's written name has in it.
        assert_eq!(base.file_name(), key("Complementary").file_name());
        assert!(key("BSL v8.2/!").file_name().starts_with("BSL_v8_2__-"));
    }

    #[test]
    fn a_translation_saves_and_loads_back() {
        let dir = std::env::temp_dir().join(format!("horizon-post-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let post = a_post();
        save_post_cache(&dir, &key("pack"), &post).unwrap();
        let read = load_post_cache(&dir, &key("pack")).unwrap();
        assert_eq!(read.folder, "world0");
        assert_eq!(read.programs.len(), 1);
        assert_eq!(read.programs[0].name, "composite");
        assert_eq!(read.programs[0].buffers, vec![0]);
        assert_eq!(read.shadow_pass, true);
        assert_eq!(read.skipped.len(), 1);
        assert_eq!(read.notes, vec!["a note".to_owned()]);
        // The custom uniforms' expressions come back with their operators.
        assert_eq!(read.textures.len(), 1);
        // A partial file doesn't stay behind.
        let names: Vec<_> = fs::read_dir(folder(&dir))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![key("pack").file_name()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_changed_key_is_a_miss_and_a_broken_file_never_loads() {
        let dir = std::env::temp_dir().join(format!("horizon-post-cache-2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(load_post_cache(&dir, &key("pack")).is_err());
        save_post_cache(&dir, &key("pack"), &a_post()).unwrap();
        // A changed option, pack or game: a different file, so a miss.
        assert!(load_post_cache(&dir, &key("other pack")).is_err());
        // A file that half wrote or hand edited reads as a miss, not a crash: without our
        // header none of it parses, and with one the parse stays in the file's room.
        let path = folder(&dir).join(key("pack").file_name());
        fs::write(&path, b"not a pack").unwrap();
        assert!(load_post_cache(&dir, &key("pack")).is_err());
        let mut broken = MAGIC.to_vec();
        broken.extend_from_slice(&[0xff; 4096]);
        fs::write(&path, &broken).unwrap();
        assert!(load_post_cache(&dir, &key("pack")).is_err());
        // And saving again puts a whole file back.
        save_post_cache(&dir, &key("pack"), &a_post()).unwrap();
        assert!(load_post_cache(&dir, &key("pack")).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pruning_forgets_uninstalled_packs_and_keeps_the_room() {
        let dir = std::env::temp_dir().join(format!("horizon-post-cache-3-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let installed = ["kept".to_owned()];
        // A pack's file that survives: its name is `kept-<hash>.hpost`.
        let kept = dir.join("cache").join("shaderpacks").join("kept-a.hpost");
        fs::create_dir_all(kept.parent().unwrap()).unwrap();
        fs::write(&kept, [0u8; 10]).unwrap();
        // Not ours: gone at once.
        let gone = dir.join("cache").join("shaderpacks").join("gone-a.hpost");
        fs::write(&gone, [0u8; 10]).unwrap();
        prune_under(&folder(&dir), &installed, 100).unwrap();
        assert!(!gone.exists());
        assert!(kept.exists());
        // Over the room, the oldest goes first; a tie goes by name.
        let b = dir.join("cache").join("shaderpacks").join("kept-b.hpost");
        fs::write(&b, [0u8; 10]).unwrap();
        prune_under(&folder(&dir), &installed, 25).unwrap();
        assert!(kept.exists() && b.exists());
        // 20 bytes over 15: the older `kept-a` goes, and with a tie in the file times,
        // by name.
        prune_under(&folder(&dir), &installed, 15).unwrap();
        assert!(!kept.exists());
        assert!(b.exists());
        // 10 bytes over 5: the last one goes too.
        prune_under(&folder(&dir), &installed, 5).unwrap();
        let left: Vec<_> = fs::read_dir(folder(&dir))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(left.is_empty());
        // A folder that isn't there is fine.
        let empty = dir.join("nowhere");
        prune_under(&empty, &installed, 100).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
