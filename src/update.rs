use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString, fs, io, os::windows::fs::OpenOptionsExt, path::Path, process::Command,
    time::Duration,
};

const REPO: &str = "gromit7/github-issues";
const ASSET: &str = "GitHub-Issues-x64.exe";
const MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Deserialize)]
pub struct Release {
    pub tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Clone, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
    size: u64,
}

fn version(tag: &str) -> Option<(u32, u32, u32)> {
    let mut parts = tag.trim_start_matches('v').split('.');
    let parsed = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(parsed)
}

pub fn available() -> Result<Option<Release>, String> {
    let result = (|| {
        let manifest = format!("https://github.com/{REPO}/releases/latest/download/update.json");
        let bytes = match crate::github::download(&manifest, 64 * 1024) {
            Ok(Some(bytes)) => Some(bytes),
            _ => crate::github::download(
                &format!("https://api.github.com/repos/{REPO}/releases/latest"),
                2 * 1024 * 1024,
            )?,
        };
        let Some(bytes) = bytes else {
            return Ok(None);
        };
        let release: Release = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        Ok((version(&release.tag_name) > version(env!("CARGO_PKG_VERSION"))).then_some(release))
    })();
    result.map_err(|error: String| format!("Проверка обновлений: {error}"))
}

pub fn check_error_message(error: &str) -> &'static str {
    if error.contains("403") || error.contains("429") {
        "GitHub ограничил доступ к обновлениям. Повторите позже."
    } else if error.contains("curl: (28)") {
        "GitHub долго не отвечает. Повторите проверку позже."
    } else if error.contains("curl: (6)") || error.contains("curl: (7)") {
        "Нет связи с GitHub. Проверьте подключение."
    } else {
        "Не удалось проверить обновления. Повторите проверку."
    }
}

pub fn stage(release: &Release) -> Result<(), String> {
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.name == ASSET)
        .ok_or("В выпуске отсутствует EXE для Windows x64.")?;
    let expected_url = format!(
        "https://github.com/{REPO}/releases/download/{}/{ASSET}",
        release.tag_name
    );
    let digest = asset
        .digest
        .as_deref()
        .and_then(|value| value.strip_prefix("sha256:"))
        .ok_or("В выпуске отсутствует SHA-256.")?;
    if asset.browser_download_url != expected_url || asset.size == 0 || asset.size > MAX_BYTES {
        return Err("Неверные данные пакета обновления.".into());
    }
    let bytes =
        crate::github::download(&expected_url, asset.size)?.ok_or("Пакет обновления не найден.")?;
    if !matches_asset(&bytes, asset.size, digest) {
        return Err("Размер или SHA-256 обновления не совпадает.".into());
    }
    let current = std::env::current_exe().map_err(|error| error.to_string())?;
    let staged = current.with_extension(format!("update-{}.exe", std::process::id()));
    let mut created = false;
    let result = (|| -> io::Result<()> {
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&staged)?;
        created = true;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        Command::new(&staged)
            .arg("--install-update")
            .arg(&current)
            .spawn()?;
        Ok(())
    })();
    if let Err(error) = result {
        if created {
            let _ = fs::remove_file(staged);
        }
        return Err(format!("Подготовка обновления: {error}"));
    }
    Ok(())
}

pub fn install(args: &[OsString]) -> io::Result<()> {
    let [target] = args else {
        return Err(io::Error::other("Missing target"));
    };
    let target = Path::new(target);
    let staged = std::env::current_exe()?;
    if !is_staged_copy(target, &staged) {
        return Err(io::Error::other("Invalid update path"));
    }
    // The exclusive handle is released and the marker removed even if the updater exits unexpectedly.
    let _lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(0x04000000)
        .open(target.with_extension("update.lock"))?;
    let ready = target.with_extension(format!("ready-{}.exe", std::process::id()));
    let backup = target.with_extension("previous.exe");
    fs::copy(&staged, &ready)?;
    let result = replace(target, &ready, &backup, &staged);
    if result.is_err() {
        let _ = fs::remove_file(ready);
    }
    result
}

fn matches_asset(bytes: &[u8], size: u64, digest: &str) -> bool {
    bytes.len() as u64 == size && format!("{:x}", Sha256::digest(bytes)) == digest
}

fn replace(target: &Path, ready: &Path, backup: &Path, staged: &Path) -> io::Result<()> {
    // Keep at most one previous version, and never replace the target with a partial copy.
    match fs::remove_file(backup) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    for retry in 0..100 {
        match fs::rename(target, &backup) {
            Ok(()) => break,
            Err(error) if retry == 99 => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    let result = fs::rename(ready, target).and_then(|_| {
        Command::new(target)
            .arg("--cleanup-update")
            .arg(staged)
            .spawn()
    });
    if let Err(error) = result {
        if target.exists() {
            fs::remove_file(target)?;
        }
        fs::rename(backup, target)?;
        let _ = Command::new(target).spawn();
        return Err(error);
    }
    Ok(())
}

fn is_staged_copy(target: &Path, staged: &Path) -> bool {
    if !target.is_absolute() || target.parent() != staged.parent() {
        return false;
    }
    let stem = target.file_stem().unwrap_or_default().to_string_lossy();
    let name = staged.file_name().unwrap_or_default().to_string_lossy();
    name.strip_prefix(&format!("{stem}.update-"))
        .and_then(|tail| tail.strip_suffix(".exe"))
        .is_some_and(|pid| pid.parse::<u32>().is_ok())
}

pub fn cleanup(staged: std::path::PathBuf) {
    let Ok(target) = std::env::current_exe() else {
        return;
    };
    if is_staged_copy(&target, &staged) {
        std::thread::spawn(move || {
            for _ in 0..30 {
                match fs::remove_file(&staged) {
                    Ok(()) => break,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_changed_payload_or_length() {
        let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(matches_asset(b"abc", 3, sha));
        assert!(!matches_asset(b"abd", 3, sha));
        assert!(!matches_asset(b"abc", 4, sha));
    }

    #[test]
    fn stable_versions_compare_numerically() {
        assert!(version("v1.10.0") > version("1.2.0"));
        assert_eq!(version("v1.2.0-rc.1"), None);
    }
}
