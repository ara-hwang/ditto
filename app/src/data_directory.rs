use std::io;
use std::path::{Path, PathBuf};

pub fn resolve(
    exe: &Path,
    local_app_data: impl FnOnce() -> Option<PathBuf>,
) -> io::Result<(PathBuf, bool)> {
    let directory = exe
        .parent()
        .ok_or_else(|| io::Error::other("Could not locate the Ditto executable folder"))?;
    match directory.join("portable").metadata() {
        Ok(marker) if marker.is_file() => return Ok((directory.to_path_buf(), true)),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let local = local_app_data().ok_or_else(|| io::Error::other("LOCALAPPDATA is not set"))?;
    Ok((local.join("DittoRust"), false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_marker_uses_executable_folder_without_appdata() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        std::fs::write(folder.path().join("portable"), b"")?;
        assert_eq!(
            resolve(&folder.path().join("ditto.exe"), || panic!(
                "consulted AppData"
            ))?,
            (folder.path().to_path_buf(), true)
        );
        Ok(())
    }

    #[test]
    fn only_a_marker_file_enables_portable_mode() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let local = folder.path().join("Local AppData");
        let exe = folder.path().join("ditto.exe");
        std::fs::write(folder.path().join("Ditto.Settings"), b"")?;
        for directory_marker in [false, true] {
            if directory_marker {
                std::fs::create_dir(folder.path().join("portable"))?;
            }
            assert_eq!(
                resolve(&exe, || Some(local.clone()))?,
                (local.join("DittoRust"), false)
            );
        }
        Ok(())
    }
}
