//! Explicit, reversible migration of the standalone UltraSS startup entry.
use serde::{Deserialize, Serialize};
use smooth_platform::util;
use std::path::{Path, PathBuf};
use windows::core::HSTRING;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_BINARY};

const NAME: &str = "UltraSS";
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

pub trait RegStore {
    fn get_run(&self, name: &str) -> Option<String>;
    fn set_run(&mut self, name: &str, value: &str) -> Result<(), String>;
    fn delete_run(&mut self, name: &str) -> Result<(), String>;
    fn get_approved(&self, name: &str) -> Option<Vec<u8>>;
    fn set_approved(&mut self, name: &str, value: &[u8]) -> Result<(), String>;
    fn delete_approved(&mut self, name: &str) -> Result<(), String>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutostartBackup {
    pub name: String,
    pub run_value: Option<String>,
    pub approved_value: Option<Vec<u8>>,
}

pub fn is_verified_ultrass_entry(value: &str) -> bool {
    value.to_ascii_lowercase().contains("ultrass.exe")
}

fn verify_command(value: &str) -> Result<(), String> {
    // A reference in another program's arguments must never authorize a change.
    let command = value.trim_start();
    let executable = match command.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"').filter(|(_, rest)| rest.is_empty() || rest.starts_with(char::is_whitespace)).map(|(path, _)| path),
        None => command.split_whitespace().next(),
    };
    let filename = executable.and_then(|path| path.rsplit(['\\', '/']).next());
    if !is_verified_ultrass_entry(value) || !filename.is_some_and(|file| file.eq_ignore_ascii_case("UltraSS.exe")) {
        return Err("Run\\UltraSS kaydındaki uygulama doğrulanamadı. Kayıt değiştirilmedi.".into());
    }
    Ok(())
}

pub fn plan_and_apply(store: &mut dyn RegStore, backup_path: &Path, dry_run: bool, enable_smooth: impl FnOnce() -> Result<(), String>) -> Result<String, String> {
    let Some(run) = store.get_run(NAME) else {
        return Ok("UltraSS otomatik başlatma kaydı bulunamadı. Değişiklik yapılmadı.".into());
    };
    verify_command(&run)?;
    if dry_run {
        return Ok(format!(
            "Önizleme: UltraSS kaydı {} dosyasına yedeklenecek, Smooth otomatik başlatılacak ve UltraSS Run ile StartupApproved kayıtları kaldırılacak. Değişiklik yapılmadı.",
            backup_path.display()
        ));
    }

    let backup = AutostartBackup { name: NAME.into(), run_value: Some(run), approved_value: store.get_approved(NAME) };
    smooth_core::store::save(backup_path, &backup).map_err(|e| format!("UltraSS yedeği yazılamadı ({}): {e}", backup_path.display()))?;
    enable_smooth().map_err(|e| format!("Smooth otomatik başlatılamadı. UltraSS kaydı korundu: {e}"))?;
    if store.get_run(NAME) != backup.run_value || store.get_approved(NAME) != backup.approved_value {
        return Err("Yedekleme sırasında UltraSS kaydı değişti. Kayıt silinmedi.".into());
    }
    store.delete_run(NAME)?;
    if backup.approved_value.is_some() {
        store.delete_approved(NAME).map_err(|e| format!("UltraSS Run kaydı kaldırıldı ancak StartupApproved silinemedi: {e}. Yedek: {}", backup_path.display()))?;
    }
    Ok(format!("Otomatik başlatma Smooth'a aktarıldı. Yedek: {}", backup_path.display()))
}

pub fn rollback(store: &mut dyn RegStore, backup_path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(backup_path).map_err(|e| format!("Yedek okunamadı ({}): {e}", backup_path.display()))?;
    let backup: AutostartBackup = serde_json::from_slice(&bytes).map_err(|e| format!("Geçersiz UltraSS yedeği: {e}"))?;
    if backup.name != NAME {
        return Err("Yedek UltraSS kaydına ait değil.".into());
    }
    if let Some(existing) = store.get_run(NAME) {
        verify_command(&existing)?;
    }
    if let Some(run) = &backup.run_value {
        verify_command(run)?;
    }
    // Restore Task Manager's disabled flag before making the command visible.
    if let Some(approved) = &backup.approved_value {
        store.set_approved(NAME, approved)?;
    }
    if let Some(run) = &backup.run_value {
        store.set_run(NAME, run)?;
    }
    Ok("UltraSS başlangıç ayarları geri yüklendi. Smooth başlangıç ayarı değiştirilmedi.".into())
}

pub struct WinRegStore;

fn delete_value(key: &str, name: &str) -> Result<(), String> {
    // util::reg_delete drops errors. Report access failures to the CLI.
    let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name)) };
    match status {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
        _ => status.ok().map_err(|e| format!("{key}\\{name} silinemedi: {e}")),
    }
}

impl RegStore for WinRegStore {
    fn get_run(&self, name: &str) -> Option<String> {
        util::reg_text(HKEY_CURRENT_USER, RUN, name)
    }

    fn set_run(&mut self, name: &str, value: &str) -> Result<(), String> {
        util::reg_set_text(HKEY_CURRENT_USER, RUN, name, value).map_err(|e| format!("Run\\{name} yazılamadı: {e}"))
    }

    fn delete_run(&mut self, name: &str) -> Result<(), String> {
        delete_value(RUN, name)
    }

    fn get_approved(&self, name: &str) -> Option<Vec<u8>> {
        util::reg_bytes(HKEY_CURRENT_USER, APPROVED, name)
    }

    fn set_approved(&mut self, name: &str, value: &[u8]) -> Result<(), String> {
        let len = u32::try_from(value.len()).map_err(|_| "StartupApproved değeri çok büyük.")?;
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(APPROVED), &HSTRING::from(name), REG_BINARY.0, Some(value.as_ptr().cast()), len).ok() }
            .map_err(|e| format!("StartupApproved\\Run\\{name} yazılamadı: {e}"))
    }

    fn delete_approved(&mut self, name: &str) -> Result<(), String> {
        delete_value(APPROVED, name)
    }
}

fn backup_path() -> PathBuf {
    util::data_dir().join("tools").join("ultrass_autostart_backup.json")
}

fn report(result: Result<String, String>) -> i32 {
    match result {
        Ok(message) => {
            println!("{message}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

pub fn run_migrate(args: &[String]) -> i32 {
    let dry_run = match args {
        [arg] if arg == "--dry-run" => true,
        [arg] if arg == "--apply" => false,
        _ => {
            eprintln!("Kullanım: smooth.exe --migrate-ultrass --dry-run | --apply");
            return 2;
        }
    };
    report(plan_and_apply(&mut WinRegStore, &backup_path(), dry_run, || {
        crate::install::set_autostart(true).map_err(|e| e.to_string())?;
        if !crate::install::autostart() {
            return Err("Smooth başlangıç kaydı etkin değil.".into());
        }
        Ok(())
    }))
}

pub fn run_rollback() -> i32 {
    report(rollback(&mut WinRegStore, &backup_path()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Mock {
        run: Option<String>,
        approved: Option<Vec<u8>>,
        writes: usize,
    }

    impl RegStore for Mock {
        fn get_run(&self, name: &str) -> Option<String> {
            assert_eq!(name, NAME);
            self.run.clone()
        }
        fn set_run(&mut self, name: &str, value: &str) -> Result<(), String> {
            assert_eq!(name, NAME);
            self.writes += 1;
            self.run = Some(value.into());
            Ok(())
        }
        fn delete_run(&mut self, name: &str) -> Result<(), String> {
            assert_eq!(name, NAME);
            self.writes += 1;
            self.run = None;
            Ok(())
        }
        fn get_approved(&self, name: &str) -> Option<Vec<u8>> {
            assert_eq!(name, NAME);
            self.approved.clone()
        }
        fn set_approved(&mut self, name: &str, value: &[u8]) -> Result<(), String> {
            assert_eq!(name, NAME);
            self.writes += 1;
            self.approved = Some(value.to_vec());
            Ok(())
        }
        fn delete_approved(&mut self, name: &str) -> Result<(), String> {
            assert_eq!(name, NAME);
            self.writes += 1;
            self.approved = None;
            Ok(())
        }
    }

    fn fixture(label: &str) -> (Mock, PathBuf) {
        let path = std::env::temp_dir().join(format!("smooth_autostart_{}_{label}_{}.json", std::process::id(), util::now()));
        let run = Some(r#""C:\Araçlar ve Yazılımlar\UltraSS.EXE" --tray"#.into());
        (Mock { run, approved: Some(vec![3, 0, 0, 0, 255, 1, 0, 2, 0, 0, 0, 9]), writes: 0 }, path)
    }

    #[test]
    fn dry_run_makes_no_changes() {
        let (mut store, path) = fixture("dry");
        let original = store.clone();
        plan_and_apply(&mut store, &path, true, || panic!("must not enable Smooth")).unwrap();
        assert_eq!(store, original);
        assert!(!path.exists());
    }

    #[test]
    fn refuses_unverified_run_entry() {
        let (mut store, path) = fixture("unverified");
        for command in ["Other.exe", "Other.exe UltraSS.exe", "NotUltraSS.exe", "UltraSS.exe.bak"] {
            store.run = Some(command.into());
            let original = store.clone();
            assert!(plan_and_apply(&mut store, &path, false, || panic!("must not enable Smooth")).is_err());
            assert_eq!(store, original);
            assert!(!path.exists());
        }
    }

    #[test]
    fn missing_entry_or_failed_backup_never_enables_smooth() {
        let (mut store, path) = fixture("backup");
        let run = store.run.take();
        plan_and_apply(&mut store, &path, false, || panic!("no UltraSS entry")).unwrap();
        assert!(!path.exists());
        store.run = run;
        let original = store.clone();
        fs::write(&path, b"not a directory").unwrap();
        assert!(plan_and_apply(&mut store, &path.join("backup.json"), false, || panic!("no backup")).is_err());
        assert_eq!(store, original);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn failed_smooth_autostart_keeps_ultrass() {
        let (mut store, path) = fixture("failed");
        let original = store.clone();
        let result = plan_and_apply(&mut store, &path, false, || {
            assert!(path.is_file());
            Err("denied".into())
        });
        assert!(result.is_err());
        assert_eq!(store, original);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn apply_and_rollback_restore_exact_values() {
        let (mut store, path) = fixture("restore");
        let original = store.clone();
        plan_and_apply(&mut store, &path, false, || {
            let saved: AutostartBackup = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved.name, NAME);
            assert_eq!(saved.run_value, original.run);
            assert_eq!(saved.approved_value, original.approved);
            Ok(())
        })
        .unwrap();
        assert_eq!((store.run.as_ref(), store.approved.as_ref()), (None, None));
        rollback(&mut store, &path).unwrap();
        assert_eq!(store.run, original.run);
        assert_eq!(store.approved, original.approved);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rollback_rejects_foreign_backup_or_replaced_entry() {
        let (mut store, path) = fixture("foreign");
        let mut backup = AutostartBackup { name: "Other".into(), run_value: store.run.clone(), approved_value: None };
        smooth_core::store::save(&path, &backup).unwrap();
        assert!(rollback(&mut store, &path).is_err());
        backup.name = NAME.into();
        smooth_core::store::save(&path, &backup).unwrap();
        store.run = Some("Other.exe".into());
        assert!(rollback(&mut store, &path).is_err());
        assert_eq!(store.writes, 0);
        fs::remove_file(path).unwrap();
    }
}
