//! Самообновление Windows и macOS поверх `yamusic_core::update`.

use yamusic_core::api::Res;
use yamusic_core::update::{http_client, AppInfo, Release};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Аргумент, с которым новая версия ждёт, пока закроется старая.
pub const AFTER_UPDATE: &str = "--after-update";

pub const CHANGELOG: &str = include_str!("../../CHANGELOG.md");

#[cfg(target_os = "macos")]
pub const APP_VERSION: &str = match option_env!("YAMUSIC_MACOS_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
#[cfg(not(target_os = "macos"))]
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Сведения о десктопном пакете для проверки релизов и загрузки обновлений.
pub const APP: AppInfo<'static> = AppInfo {
    name: env!("CARGO_PKG_NAME"),
    version: APP_VERSION,
    repository: env!("CARGO_PKG_REPOSITORY"),
};

fn old_path(path: &Path) -> PathBuf {
    path.with_extension(if cfg!(target_os = "macos") { "yamusic-update-backup.app" } else { "old.exe" })
}

/// Скачать новый exe, проверить SHA-256 и подменить запущенный файл.
#[cfg(not(target_os = "macos"))]
pub fn install(r: &Release) -> Res<PathBuf> {
    let (url, size, sha) = r.exe.as_ref().ok_or("у релиза нет exe")?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let bytes = http_client(APP)?
        .get(url)
        .timeout(Duration::from_secs(600))
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.bytes())
        .map_err(|e| format!("загрузка: {}", yamusic_core::config::chain(&e)))?;
    if bytes.len() as u64 != *size {
        return Err("файл скачался не целиком".into());
    }
    let got: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    if &got != sha {
        return Err("контрольная сумма не совпала".into());
    }
    let new = exe.with_extension("new.exe");
    std::fs::write(&new, &bytes).map_err(|e| format!("нет доступа к папке {}: {e}", exe.parent().unwrap_or(&exe).display()))?;
    let old = old_path(&exe);
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(&exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(format!("не удалось заменить exe: {e}"));
    }
    if let Err(e) = std::fs::rename(&new, &exe) {
        let _ = std::fs::rename(&old, &exe);
        return Err(format!("не удалось заменить exe: {e}"));
    }
    Ok(exe)
}

/// Запустить обновлённый exe. Он дождётся, пока этот процесс закроется.
#[cfg(not(target_os = "macos"))]
pub fn relaunch(exe: &Path) -> Res<()> {
    std::process::Command::new(exe)
        .arg(AFTER_UPDATE)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("новая версия не запустилась: {e}"))
}

/// Убрать exe прошлой версии, оставшийся после обновления.
#[cfg(not(target_os = "macos"))]
pub fn cleanup() {
    let Ok(exe) = std::env::current_exe() else { return };
    let old = old_path(&exe);
    if !old.exists() {
        return;
    }
    std::thread::spawn(move || {
        for _ in 0..10 {
            if std::fs::remove_file(&old).is_ok() || !old.exists() {
                return;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

#[cfg(target_os = "macos")]
const BACKUP_MARKER: &str = ".yamusic-update-backup";

#[cfg(target_os = "macos")]
const BUNDLE_EXE: &str = "Contents/MacOS/yamusic-rs";

#[cfg(target_os = "macos")]
const SIGN_CERT_SHA256: &str = "4a575af5753062fa5cf2a2431c84ce0aced3d03bc970c46b67cd8e805549dc17";

#[cfg(target_os = "macos")]
const SIGNATURE_MISMATCH: &str = "подпись обновления не совпадает";

#[cfg(target_os = "macos")]
fn bundle_path(exe: &Path) -> Option<&Path> {
    let app = exe.parent()?.parent()?.parent()?;
    (app.extension().is_some_and(|ext| ext == "app") && exe == app.join(BUNDLE_EXE)).then_some(app)
}

#[cfg(target_os = "macos")]
fn verify_signing_certificate(app: &Path, stage: &Path, prefix: &str, arch: Option<&str>) -> Res<Vec<u8>> {
    let mut display = std::process::Command::new("/usr/bin/codesign");
    if let Some(arch) = arch {
        display.args(["--arch", arch]);
    }
    let output = display
        .args(["--display", "--verbose=1"])
        .arg(format!("--extract-certificates={prefix}"))
        .arg(app)
        .current_dir(stage)
        .output()
        .map_err(|_| SIGNATURE_MISMATCH)?;
    if !output.status.success() {
        return Err(SIGNATURE_MISMATCH.into());
    }
    verify_leaf_certificate(std::fs::read(stage.join(format!("{prefix}0"))), SIGN_CERT_SHA256)?;
    Ok(output.stderr)
}

#[cfg(target_os = "macos")]
fn verify_leaf_certificate(cert: std::io::Result<Vec<u8>>, expected: &str) -> Res<()> {
    let cert = cert.map_err(|_| SIGNATURE_MISMATCH)?;
    if format!("{:x}", Sha256::digest(cert)) != expected {
        return Err(SIGNATURE_MISMATCH.into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn verify_update(new: &Path, stage: &Path) -> Res<()> {
    let verified = std::process::Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(new)
        .output()
        .is_ok_and(|output| output.status.success());

    // У срезов универсального приложения могут быть разные подписи.
    let details = verify_signing_certificate(new, stage, "new", None)?;
    let details = String::from_utf8_lossy(&details);
    let format = details.lines().rev()
        .find_map(|line| line.strip_prefix("Format="))
        .and_then(|line| line.strip_prefix("app bundle with Mach-O "))
        .ok_or(SIGNATURE_MISMATCH)?;
    if let Some(architectures) = format.strip_prefix("universal (") {
        let architectures = architectures.strip_suffix(')').ok_or(SIGNATURE_MISMATCH)?;
        for (index, arch) in architectures.split_ascii_whitespace().enumerate() {
            verify_signing_certificate(new, stage, &format!("slice-{index}-cert"), Some(arch))?;
        }
    } else if !format.starts_with("thin (") {
        return Err(SIGNATURE_MISMATCH.into());
    }

    if !verified {
        return Err("повреждена подпись обновления".into());
    }
    Ok(())
}

/// Скачать и проверить ZIP, заменить бандл на том же томе и запустить новую версию.
#[cfg(target_os = "macos")]
pub fn install(r: &Release, mut on_progress: impl FnMut(u64, u64)) -> Res<()> {
    use std::fs;
    use std::io::{Read, Write};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::process::Command;

    let exe = std::env::current_exe().map_err(|_| "не найден путь приложения")?;
    let app = bundle_path(&exe).ok_or("обновление доступно только для .app")?;
    let parent = app.parent().ok_or("не найдена папка приложения")?;
    let (url, size, sha) = r.exe.as_ref().ok_or("у релиза нет ZIP")?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let stage = parent.join(format!(".yamusic-rs-update-{}-{stamp}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&stage).map_err(|e| format!("нет доступа к папке {}: {e}", parent.display()))?;
    let result = (|| {
        let zip = stage.join("update.zip");
        let mut response = http_client(APP)?
            .get(url)
            .timeout(Duration::from_secs(600))
            .send()
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("загрузка: {}", yamusic_core::config::chain(&e)))?;
        let mut file = fs::File::create(&zip).map_err(|e| format!("не удалось создать ZIP: {e}"))?;
        let mut hash = Sha256::new();
        let mut downloaded = 0;
        let mut buf = [0; 64 * 1024];
        on_progress(downloaded, *size);
        loop {
            let n = response.read(&mut buf).map_err(|e| format!("загрузка: {e}"))?;
            if n == 0 {
                break;
            }
            downloaded += n as u64;
            if downloaded > *size {
                return Err("размер ZIP не совпал".into());
            }
            file.write_all(&buf[..n]).map_err(|e| format!("не удалось записать ZIP: {e}"))?;
            hash.update(&buf[..n]);
            on_progress(downloaded, *size);
        }
        drop(file);
        if downloaded != *size {
            return Err("файл скачался не целиком".into());
        }
        if format!("{:x}", hash.finalize()) != *sha {
            return Err("контрольная сумма не совпала".into());
        }

        let unpacked = stage.join("unpacked");
        let status = Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(&zip).arg(&unpacked)
            .status().map_err(|e| format!("не удалось запустить ditto: {e}"))?;
        if !status.success() {
            return Err("не удалось распаковать ZIP".into());
        }
        let new = fs::read_dir(&unpacked).map_err(|e| format!("не удалось прочитать распакованный ZIP: {e}"))?
            .filter_map(Result::ok)
            .find(|e| e.path().extension().is_some_and(|ext| ext == "app")
                && e.file_type().is_ok_and(|t| t.is_dir())
                && e.path().join(BUNDLE_EXE).is_file())
            .ok_or("в ZIP нет приложения")?
            .path();

        if !new.join("Contents/Info.plist").is_file() {
            return Err("в приложении нет Info.plist".into());
        }
        let executable = fs::metadata(new.join(BUNDLE_EXE))
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
        if !executable {
            return Err("файл yamusic-rs в приложении не исполняемый".into());
        }

        verify_update(&new, &stage)?;

        let old = old_path(app);
        match old.symlink_metadata() {
            Ok(_) => return Err(format!("путь резервной копии уже занят: {}", old.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("не удалось проверить путь резервной копии: {e}")),
        }
        fs::rename(app, &old).map_err(|e| format!("не удалось заменить .app: {e}"))?;
        let marker = old.join(BACKUP_MARKER);
        let mut marked = false;
        let result = (|| {
            fs::File::create_new(&marker).map_err(|e| format!("не удалось пометить резервную копию: {e}"))?;
            marked = true;
            fs::rename(&new, app).map_err(|e| format!("не удалось заменить .app: {e}"))?;
            let launched = Command::new("/usr/bin/open").arg("-n").arg(app).args(["--args", AFTER_UPDATE]).status();
            match launched {
                Ok(status) if status.success() => Ok(()),
                failure => {
                    let e = match failure {
                        Ok(status) => status.to_string(),
                        Err(e) => e.to_string(),
                    };
                    fs::rename(app, &new).map_err(|restore| format!("новая версия не запустилась: {e}, не удалось переместить .app для отката: {restore}"))?;
                    Err(format!("новая версия не запустилась: {e}"))
                }
            }
        })();
        if let Err(e) = result {
            if marked {
                let _ = fs::remove_file(&marker);
            }
            if let Err(restore) = fs::rename(&old, app) {
                yamusic_core::config::log(format!("обновление .app: {e}, откат: {restore}"));
                return Err(format!("не удалось вернуть старую версию из {}", old.display()));
            }
            return Err(e);
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&stage);
    result
}

#[cfg(target_os = "macos")]
pub fn cleanup() {
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(app) = bundle_path(&exe) else { return };
    let old = old_path(app);
    if !old.symlink_metadata().is_ok_and(|m| m.is_dir())
        || !old.join(BACKUP_MARKER).symlink_metadata().is_ok_and(|m| m.is_file())
    {
        return;
    }
    if let Err(e) = std::fs::remove_dir_all(&old) {
        yamusic_core::config::log(format!("не удалось удалить резервную копию: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn paths() {
        assert_eq!(old_path(Path::new(r"C:\a\yamusic-rs.exe")), Path::new(r"C:\a\yamusic-rs.old.exe"));
        assert_eq!(APP.name, "yamusic-rs");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn bundle_paths() {
        let app = Path::new("/Applications/Яндекс Музыка RS.app");
        assert_eq!(bundle_path(&app.join(BUNDLE_EXE)), Some(app));
        assert_eq!(old_path(app), Path::new("/Applications/Яндекс Музыка RS.yamusic-update-backup.app"));
        assert_eq!(bundle_path(Path::new("/project/target/fast/yamusic-rs")), None);
        assert_eq!(bundle_path(&app.join("Contents/Resources/yamusic-rs")), None);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn leaf_certificate_requires_matching_fingerprint() {
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(verify_leaf_certificate(Ok(b"abc".to_vec()), expected), Ok(()));
        let mismatch = Err(SIGNATURE_MISMATCH.into());
        assert_eq!(verify_leaf_certificate(Ok(b"abd".to_vec()), expected), mismatch);
        assert_eq!(verify_leaf_certificate(Ok(Vec::new()), expected), mismatch);
        assert_eq!(
            verify_leaf_certificate(Err(std::io::ErrorKind::NotFound.into()), expected),
            mismatch,
        );
    }
}
