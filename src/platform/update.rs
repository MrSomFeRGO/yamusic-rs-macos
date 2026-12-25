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
fn universal_architectures(details: &str) -> Res<Vec<&str>> {
    let archs: Vec<_> = details.lines().rev()
        .find_map(|line| line.strip_prefix("Format="))
        .and_then(|s| s.strip_prefix("app bundle with Mach-O universal ("))
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or_default().split_ascii_whitespace().collect();
    if !archs.contains(&"arm64") || !archs.contains(&"x86_64") {
        return Err("для обновления нужна сборка arm64 и x86_64".into());
    }
    Ok(archs)
}

#[cfg(target_os = "macos")]
fn verify_plist(info: &serde_json::Value, current: &str, release: &str) -> Res<()> {
    if info["CFBundleIdentifier"] != super::sys::APP_ID || info["CFBundleExecutable"] != APP.name {
        return Err("обновление предназначено для другого приложения".into());
    }
    let short = info["CFBundleShortVersionString"].as_str().unwrap_or_default();
    let build = info["CFBundleVersion"].as_str().unwrap_or_default();
    if !yamusic_core::update::matches_macos_release(current, release, short, build) {
        return Err("версия приложения не соответствует обновлению".into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn verify_update(new: &Path, stage: &Path, release: &str) -> Res<()> {
    use std::process::Command;
    let verified = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict", "--all-architectures"])
        .arg(new)
        .output()
        .is_ok_and(|output| output.status.success());
    if !verified {
        return Err("повреждена подпись обновления".into());
    }
    // У срезов универсального приложения могут быть разные подписи.
    let details = verify_signing_certificate(new, stage, "new", None)?;
    let details = String::from_utf8_lossy(&details);
    for (index, arch) in universal_architectures(&details)?.into_iter().enumerate() {
        verify_signing_certificate(new, stage, &format!("slice-{index}-cert"), Some(arch))?;
    }
    let plist = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(new.join("Contents/Info.plist"))
        .output().map_err(|e| format!("не удалось прочитать Info.plist: {e}"))?;
    if !plist.status.success() {
        return Err("не удалось прочитать Info.plist обновления".into());
    }
    let info = serde_json::from_slice(&plist.stdout).map_err(|_| "неверный Info.plist обновления")?;
    verify_plist(&info, APP_VERSION, release)
}

// Darwin, <sys/stdio.h>. На томах без поддержки обмена оставляем установленную версию на месте.
#[cfg(target_os = "macos")]
const RENAME_SWAP: u32 = 0x00000002;
#[cfg(target_os = "macos")]
const RENAME_EXCL: u32 = 0x00000004;

#[cfg(target_os = "macos")]
fn rename_bundle(from: &Path, to: &Path, flags: u32) -> std::io::Result<()> {
    use std::ffi::{c_char, CString};
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" {
        fn renamex_np(from: *const c_char, to: *const c_char, flags: u32) -> i32;
    }
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // Обе строки завершаются нулём и живут до возврата из renamex_np.
    if unsafe { renamex_np(from.as_ptr(), to.as_ptr(), flags) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn backup_paths(app: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    std::iter::once(old_path(app)).chain((1..).map(move |n| app.with_extension(format!("yamusic-update-backup-{n}.app"))))
}

#[cfg(target_os = "macos")]
fn replace_bundle(app: &Path, new: &Path, launch: impl FnOnce() -> Res<()>) -> Res<()> {
    // После сбоя до записи маркера старую копию нельзя отличить от чужого файла.
    let mut paths = backup_paths(app);
    let old = loop {
        let path = paths.next().unwrap();
        match rename_bundle(new, &path, RENAME_EXCL) {
            Ok(()) => break path,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("не удалось подготовить {}: {e}", path.display())),
        }
    };
    if let Err(e) = rename_bundle(app, &old, RENAME_SWAP) {
        let _ = rename_bundle(&old, new, RENAME_EXCL);
        return Err(format!("не удалось заменить .app: {e}"));
    }
    let marker = old.join(BACKUP_MARKER);
    let marked = std::fs::File::create_new(&marker);
    let result = match &marked {
        Ok(_) => launch(),
        Err(e) => Err(format!("не удалось пометить резервную копию: {e}")),
    };
    if let Err(e) = result {
        if marked.is_ok() {
            let _ = std::fs::remove_file(marker);
        }
        rename_bundle(app, &old, RENAME_SWAP)
            .map_err(|restore| format!("{e}, не удалось вернуть {}: {restore}", old.display()))?;
        rename_bundle(&old, new, RENAME_EXCL)
            .map_err(|cleanup| format!("{e}, не удалось убрать {}: {cleanup}", old.display()))?;
        return Err(e);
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

        verify_update(&new, &stage, &r.version)?;
        replace_bundle(app, &new, || {
            let status = Command::new("/usr/bin/open").arg("-n").arg(app).args(["--args", AFTER_UPDATE])
                .status().map_err(|e| format!("новая версия не запустилась: {e}"))?;
            if !status.success() {
                return Err(format!("новая версия не запустилась: {status}"));
            }
            Ok(())
        })
    })();
    let _ = fs::remove_dir_all(&stage);
    result
}

#[cfg(target_os = "macos")]
pub fn cleanup() {
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(app) = bundle_path(&exe) else { return };
    cleanup_backups(app);
}

#[cfg(target_os = "macos")]
fn cleanup_backups(app: &Path) {
    use std::os::unix::ffi::OsStrExt;

    let (Some(parent), Some(stem)) = (app.parent(), app.file_stem()) else { return };
    let Ok(entries) = std::fs::read_dir(parent) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(suffix) = name.as_bytes().strip_prefix(stem.as_bytes())
            .and_then(|s| s.strip_prefix(b".yamusic-update-backup"))
            .and_then(|s| s.strip_suffix(b".app")) else { continue };
        // Только ненумерованная копия или -1, -2, … в точности как в backup_paths.
        if !suffix.is_empty() && !matches!(suffix, [b'-', b'1'..=b'9', rest @ ..] if rest.iter().all(u8::is_ascii_digit)) {
            continue;
        }
        let old = entry.path();
        if !entry.file_type().is_ok_and(|t| t.is_dir()) || !old.join(BACKUP_MARKER).symlink_metadata().is_ok_and(|m| m.is_file()) {
            continue;
        }
        if let Err(e) = std::fs::remove_dir_all(&old) {
            yamusic_core::config::log(format!("не удалось удалить резервную копию: {e}"));
        }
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
    fn signed_bundle_identity_and_architectures() {
        let info = serde_json::json!({
            "CFBundleIdentifier": "io.github.spolzermod.yamusic-rs",
            "CFBundleExecutable": "yamusic-rs",
            "CFBundleShortVersionString": "1.2.2",
            "CFBundleVersion": "102.2.1",
        });
        assert!(verify_plist(&info, "1.2.1-3", "1.2.2-1").is_ok());
        for key in ["CFBundleIdentifier", "CFBundleExecutable", "CFBundleShortVersionString", "CFBundleVersion"] {
            let mut wrong = info.clone();
            wrong[key] = "other".into();
            assert!(verify_plist(&wrong, "1.2.1-3", "1.2.2-1").is_err());
            wrong[key] = serde_json::Value::Null;
            assert!(verify_plist(&wrong, "1.2.1-3", "1.2.2-1").is_err());
        }
        for (format, valid) in [
            ("thin (arm64)", false),
            ("universal (x86_64 arm64e)", false),
            ("universal (arm64)", false),
            ("universal (x86_64 arm64)", true),
            ("universal (arm64 x86_64)", true),
        ] {
            let details = format!("Format=app bundle with Mach-O {format}\n");
            assert_eq!(universal_architectures(&details).is_ok(), valid);
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn cleanup_skips_gaps_unrelated_bundles_and_symlinks() {
        use std::{fs, os::unix::fs::symlink};
        let dir = std::env::temp_dir().join(format!("yamusic-cleanup-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let app = dir.join("Музыка.test.app");
        let marked = |path: &Path| {
            fs::create_dir(path).unwrap();
            fs::write(path.join(BACKUP_MARKER), []).unwrap();
        };
        let backup = |n| backup_paths(&app).nth(n).unwrap();
        marked(&backup(0));
        marked(&backup(4));
        let foreign = dir.join("Другая.yamusic-update-backup-2.app");
        marked(&foreign);
        symlink(&foreign, backup(5)).unwrap();
        fs::create_dir(backup(6)).unwrap();
        symlink(foreign.join(BACKUP_MARKER), backup(6).join(BACKUP_MARKER)).unwrap();
        let invalid = ["-0", "-01", "-1x", "--2", "-"].map(|s| app.with_extension(format!("yamusic-update-backup{s}.app")));
        for path in &invalid {
            marked(path);
        }
        cleanup_backups(&app);
        assert!(!backup(0).exists() && !backup(4).exists());
        assert!(foreign.is_dir() && backup(5).is_symlink() && backup(6).is_dir());
        assert!(invalid.iter().all(|p| p.is_dir()));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn bundle_swap_preserves_backup_and_rolls_back_launch_failure() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("yamusic-swap-{}", std::process::id()));
        let app = dir.join("Музыка.app");
        let new = dir.join("stage/new.app");
        let orphan = old_path(&app);
        fs::create_dir(&dir).unwrap();
        fs::create_dir(&app).unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(app.join("old"), []).unwrap();
        fs::write(new.join("new"), []).unwrap();
        fs::create_dir(&orphan).unwrap();
        let old = backup_paths(&app).nth(1).unwrap();
        let failed = replace_bundle(&app, &new, || {
            assert!(app.join("new").is_file());
            assert!(old.join("old").is_file());
            Err("ошибка запуска".into())
        });
        assert_eq!(failed, Err("ошибка запуска".into()));
        assert!(app.join("old").is_file());
        assert!(!app.join(BACKUP_MARKER).exists());
        assert!(!old.exists());
        replace_bundle(&app, &new, || Ok(())).unwrap();
        assert!(app.join("new").is_file());
        assert!(old.join("old").is_file());
        assert!(old.join(BACKUP_MARKER).is_file());
        cleanup_backups(&app);
        assert!(!old.exists());
        assert!(orphan.is_dir());
        fs::remove_dir_all(dir).unwrap();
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
