use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

pub(super) fn absolute(path: &Path) -> io::Result<PathBuf> {
    let mut result = PathBuf::new();
    for component in std::path::absolute(path)?.components() {
        match component {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            _ => result.push(component),
        }
    }
    Ok(result)
}

fn is_system_symlink(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        matches!(path.to_str(), Some("/tmp" | "/var" | "/etc"))
    }
    #[cfg(target_os = "linux")]
    {
        matches!(
            path.to_str(),
            Some("/var/run" | "/var/lock" | "/bin" | "/sbin" | "/lib" | "/lib64")
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = path;
        false
    }
}

pub fn safe_dir(dir: &Path) -> io::Result<()> {
    let mut current = PathBuf::new();
    for component in absolute(dir)?.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(info) if info.is_dir() => continue,
            Ok(info)
                if info.file_type().is_symlink()
                    && is_system_symlink(&current)
                    && fs::metadata(&current).is_ok_and(|target| target.is_dir()) =>
            {
                continue;
            }
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "unsafe directory {}",
                    current.display()
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                DirBuilder::new().mode(0o700).create(&current)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub fn regular_or_missing(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() => Ok(()),
        Ok(_) => Err(io::Error::other(format!(
            "refusing non-regular file {}",
            path.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub struct Lock(PathBuf);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn lock(path: &Path) -> io::Result<Lock> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "cannot acquire lock {} (remove only after confirming no writer): {error}",
                    path.display()
                ),
            )
        })?;
    Ok(Lock(path.to_owned()))
}

pub fn atomic_file(path: &Path, data: &[u8]) -> io::Result<()> {
    regular_or_missing(path)?;
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("missing parent directory"))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".vpsctl-write-")
        .tempfile_in(dir)?;
    temp.as_file()
        .set_permissions(Permissions::from_mode(0o600))?;
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}
