//! mpv accepts paths, so publish the embedded Anime4K v4.0.1 files on demand.
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use runefin_core::config::{ShaderPreset, cache_dir};

macro_rules! shader {
    ($name:literal) => {
        (
            concat!("Anime4K_", $name, ".glsl"),
            include_str!(concat!("../shaders/anime4k/Anime4K_", $name, ".glsl")),
        )
    };
}

pub fn glsl_shader_chain(preset: ShaderPreset) -> Result<String, String> {
    chain_in(preset, &cache_dir().join("shaders/anime4k/v4.0.1"))
}

fn chain_in(preset: ShaderPreset, dir: &Path) -> Result<String, String> {
    let restore = match preset {
        ShaderPreset::Reference => return Ok(String::new()),
        ShaderPreset::Anime4kA => Some(shader!("Restore_CNN_M")),
        ShaderPreset::Anime4kB => Some(shader!("Restore_CNN_Soft_M")),
        ShaderPreset::Anime4kC => None,
    };
    let shaders = std::iter::once(shader!("Clamp_Highlights"))
        .chain(restore)
        .chain([
            shader!("Upscale_CNN_x2_M"),
            shader!("AutoDownscalePre_x2"),
            shader!("AutoDownscalePre_x4"),
            shader!("Upscale_CNN_x2_S"),
        ]);
    // A lossy path or embedded separator would silently load different files.
    let root = dir
        .to_str()
        .filter(|s| !s.contains(':'))
        .ok_or_else(|| format!("invalid mpv shader path: {}", dir.display()))?;
    fs::create_dir_all(dir).map_err(|e| format!("create {root}: {e}"))?;
    let mut paths = Vec::with_capacity(6);
    for (name, source) in shaders {
        let path = format!("{root}/{name}");
        write_if_changed(Path::new(&path), source.as_bytes())
            .map_err(|e| format!("write {path}: {e}"))?;
        paths.push(path);
    }
    Ok(paths.join(":"))
}

fn write_if_changed(path: &Path, contents: &[u8]) -> io::Result<()> {
    if fs::read(path).is_ok_and(|existing| existing == contents) {
        return Ok(());
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let (temp, mut file) = loop {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_extension(format!("{}.{seq}.tmp", std::process::id()));
        match fs::File::create_new(&temp) {
            Ok(file) => break (temp, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let result = file
        .write_all(contents)
        .and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("runefin-shaders-{tag}-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn exact_chains_and_valid_hooks() {
        let tmp = TempDir::new("chains");
        let dir = tmp.0.join("cache");
        assert_eq!(chain_in(ShaderPreset::Reference, &dir).unwrap(), "");
        assert!(!dir.exists());
        for (preset, restore) in [
            (ShaderPreset::Anime4kA, Some("Restore_CNN_M")),
            (ShaderPreset::Anime4kB, Some("Restore_CNN_Soft_M")),
            (ShaderPreset::Anime4kC, None),
        ] {
            let mut expected = vec![
                "Clamp_Highlights",
                "Upscale_CNN_x2_M",
                "AutoDownscalePre_x2",
                "AutoDownscalePre_x4",
                "Upscale_CNN_x2_S",
            ];
            if let Some(name) = restore {
                expected.insert(1, name);
            }
            let chain = chain_in(preset, &dir).unwrap();
            assert_eq!(chain.split(':').count(), expected.len());
            for (path, name) in chain.split(':').zip(expected) {
                assert_eq!(Path::new(path), dir.join(format!("Anime4K_{name}.glsl")));
                let source = fs::read_to_string(path).unwrap();
                for hook in ["//!DESC", "//!HOOK", "//!BIND", "vec4 hook("] {
                    assert!(source.contains(hook), "{path} lacks {hook}");
                }
            }
        }
    }

    #[test]
    fn mpv_replaces_then_clears_the_shader_list() {
        let mpv = crate::tests::Mpv::headless();
        let tmp = TempDir::new("mpv");
        for preset in [
            ShaderPreset::Anime4kA,
            ShaderPreset::Anime4kB,
            ShaderPreset::Anime4kC,
            ShaderPreset::Reference,
        ] {
            let chain = chain_in(preset, &tmp.0).unwrap();
            crate::set_shader_chain(mpv.0, &chain).unwrap();
            let paths: Vec<_> = chain.split_terminator(':').collect();
            assert_eq!(
                crate::mpv_get_json(mpv.0, "glsl-shaders").unwrap(),
                serde_json::json!(paths)
            );
        }
    }

    #[test]
    fn identical_files_are_not_replaced_and_corruption_is_repaired() {
        let tmp = TempDir::new("repair");
        let extract = || chain_in(ShaderPreset::Anime4kB, &tmp.0).unwrap();
        let first = extract();
        let path = tmp.0.join("Anime4K_Restore_CNN_Soft_M.glsl");
        let inode = fs::metadata(&path).unwrap().ino();
        assert_eq!(first, extract());
        assert_eq!(inode, fs::metadata(&path).unwrap().ino());
        fs::write(&path, b"corrupted").unwrap();
        assert_eq!(first, extract());
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            shader!("Restore_CNN_Soft_M").1
        );
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 6);
    }

    #[test]
    fn concurrent_materialization_is_safe() {
        let tmp = TempDir::new("concurrent");
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let chain = chain_in(ShaderPreset::Anime4kA, &tmp.0).unwrap();
                    for path in chain.split(':') {
                        assert!(fs::read_to_string(path).unwrap().contains("//!DESC"));
                    }
                });
            }
        });
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 6);
    }
}
