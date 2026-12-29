#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod common;
mod http;
mod update;

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use common::{
    confirm, create_start_menu_shortcut, current_user, delete_run_keys, delete_scheduled_tasks,
    install_dir, msg, reg_add_dword, reg_add_sz, schedule_self_delete_dir, uninstall_common_steps,
    write_ico_from_png, write_task_xml, ARP_KEY, CREATE_NO_WINDOW, TASK_NAME, UNINSTALLER_EXE_NAME,
};

const APP_EXE: &[u8] = include_bytes!("../app/SnippingT.exe");
const UNINSTALL_EXE: &[u8] = include_bytes!("../app/SnippingT-Uninstall.exe");
const ICON_PNG: &[u8] = include_bytes!("../../ui/icon.png");

const SETUP_W: f32 = 520.0;
const SETUP_H: f32 = 540.0;

type SharedUpdate = Arc<Mutex<Option<update::UpdateInfo>>>;

fn write_file_retry(path: &Path, bytes: &[u8]) -> Result<(), String> {
    match fs::write(path, bytes) {
        Ok(()) => Ok(()),
        Err(first) => {
            common::kill_app_processes();
            std::thread::sleep(std::time::Duration::from_millis(600));
            fs::write(path, bytes).map_err(|e| {
                format!(
                    "Не удалось записать {}: {e} (первая попытка: {first})",
                    path.display()
                )
            })
        }
    }
}

fn register_uninstall_entry(exe_bytes_len: u64) {
    let u_path = common::uninstaller_path();
    let ico = common::icon_path();
    let dir = install_dir();

    let _ = reg_add_sz(ARP_KEY, "DisplayName", "Snipping.T");
    let _ = reg_add_sz(ARP_KEY, "DisplayVersion", env!("CARGO_PKG_VERSION"));
    let _ = reg_add_sz(ARP_KEY, "Publisher", "Snipping.T");
    let _ = reg_add_sz(ARP_KEY, "DisplayIcon", &format!("{},0", ico.to_string_lossy()));
    let _ = reg_add_sz(ARP_KEY, "InstallLocation", &dir.to_string_lossy());
    let _ = reg_add_sz(ARP_KEY, "UninstallString", &format!("\"{}\"", u_path.to_string_lossy()));
    let _ = reg_add_sz(
        ARP_KEY,
        "QuietUninstallString",
        &format!("\"{}\" /S", u_path.to_string_lossy()),
    );
    let _ = reg_add_dword(ARP_KEY, "NoModify", 1);
    let _ = reg_add_dword(ARP_KEY, "NoRepair", 1);
    let total_kb = (exe_bytes_len + UNINSTALL_EXE.len() as u64) / 1024;
    let _ = reg_add_dword(ARP_KEY, "EstimatedSize", total_kb as u32);
}

fn install(autostart: bool) -> Result<(), String> {
    let dir = install_dir();
    let exe_path = dir.join("SnippingT.exe");

    common::kill_app_processes();
    fs::create_dir_all(&dir).map_err(|e| format!("Не удалось создать папку установки: {e}"))?;

    write_file_retry(&exe_path, APP_EXE)?;
    write_file_retry(&dir.join(UNINSTALLER_EXE_NAME), UNINSTALL_EXE)
        .map_err(|e| format!("Не удалось записать деинсталлятор: {e}"))?;
    write_ico_from_png(ICON_PNG, &common::icon_path())
        .map_err(|e| format!("Не удалось записать иконку: {e}"))?;

    // Clean legacy registry/task autostart leftovers.
    delete_run_keys();
    delete_scheduled_tasks();

    // Heal OS-level modifications left by older installers (deny ACL on ScreenClippingHost,
    // changed owner, removed/deprovisioned Snipping Tool packages). Never removes system apps.
    common::repair_system_traces();

    // Remove legacy install folders (outside the current one).
    let program_files =
        std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
    for old in [
        PathBuf::from(&program_files).join("RustSnippingTool"),
        dir.parent().unwrap_or(Path::new("C:\\")).join("RustSnippingTool"),
    ] {
        if old.exists() && old != dir {
            let _ = fs::remove_dir_all(&old);
        }
    }

    if autostart {
        let user = current_user();
        let xml_path = write_task_xml(&user, &exe_path)
            .ok_or_else(|| "Не удалось подготовить файл задачи планировщика".to_string())?;
        let xml_str = xml_path.to_string_lossy().to_string();
        let ok = common::run("schtasks.exe", &["/Create", "/TN", TASK_NAME, "/XML", &xml_str, "/F"]);
        let _ = fs::remove_file(&xml_path);
        if !ok {
            return Err("Не удалось создать задачу планировщика (schtasks /Create).".to_string());
        }
    }

    register_uninstall_entry(APP_EXE.len() as u64);
    create_start_menu_shortcut();

    // Start the app in background (elevated without UAC through the task if it exists).
    let mut started = false;
    if autostart {
        started = common::run("schtasks.exe", &["/Run", "/TN", TASK_NAME]);
        if started {
            std::thread::sleep(std::time::Duration::from_millis(600));
        }
    }
    if !started {
        Command::new(&exe_path)
            .current_dir(&dir)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Не удалось запустить программу: {e}"))?;
    }

    Ok(())
}

fn uninstall_interactive_from_setup() {
    let _ = uninstall_common_steps();
    let dir = install_dir();
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
    if dir.exists() {
        // Fallback if something still locks a file: remove right after process exit.
        schedule_self_delete_dir(&dir);
    }
}

fn center_setup_window(ui: &InstallerWindow) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                let sf = ui.window().scale_factor();
                let pw = (SETUP_W * sf).round() as i32;
                let ph = (SETUP_H * sf).round() as i32;
                let r = mi.rcWork;
                let x = r.left + ((r.right - r.left - pw).max(0) / 2);
                let y = r.top + ((r.bottom - r.top - ph).max(0) / 2);
                ui.window().set_position(slint::PhysicalPosition::new(x, y));
            }
        }
    }
}

/// Check GitHub Releases in a background thread and reflect the result in the setup UI.
fn spawn_update_check(ui_weak: slint::Weak<InstallerWindow>, latest: SharedUpdate) {
    std::thread::spawn(move || {
        let current = env!("CARGO_PKG_VERSION").to_string();
        let repo = update::github_repo();
        let result = update::check_for_update(&current);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            match result {
                Ok(info) => {
                    if info.update_available {
                        ui.set_latest_version(info.latest_version.clone().into());
                        ui.set_has_update_asset(info.setup_asset.is_some());
                        ui.set_update_state(2);
                        ui.set_update_title(format!("Доступна новая версия {}", info.latest_version).into());
                        ui.set_update_detail(format!("У вас {} · GitHub: {}", current, repo).into());
                        *latest.lock().unwrap() = Some(info);
                    } else {
                        *latest.lock().unwrap() = None;
                        ui.set_update_state(1);
                        ui.set_update_title(format!("Установлена последняя версия ({current})").into());
                        ui.set_update_detail(format!("Проверено на GitHub · {repo}").into());
                    }
                }
                Err(_) => {
                    *latest.lock().unwrap() = None;
                    ui.set_update_state(3);
                    ui.set_update_title("Не удалось проверить обновления".into());
                    ui.set_update_detail(
                        "GitHub недоступен — установка с этого ПК работает и без сети.".into(),
                    );
                }
            }
        });
    });
}

fn main() -> Result<(), slint::PlatformError> {
    let args: Vec<String> = std::env::args().map(|a| a.to_ascii_lowercase()).collect();
    let has = |names: &[&str]| args.iter().any(|a| names.iter().any(|n| a == n));

    let uninstall_flag = has(&["/uninstall", "--uninstall"]);
    let silent = has(&["/s", "--silent", "-s", "/q", "--quiet"]);
    let no_update = has(&["--no-update", "/no-update", "-noupdate", "--offline"]);
    let no_autostart = has(&["--no-autostart", "/no-autostart"]);

    if uninstall_flag {
        if silent {
            uninstall_interactive_from_setup();
        } else if confirm("Удалить Snipping.T полностью?\n\nПрограмма, автозагрузка, задача планировщика, настройки и временные файлы будут удалены, системные параметры восстановлены.") {
            uninstall_interactive_from_setup();
            msg("Snipping.T полностью удалён без следов.", false);
        }
        return Ok(());
    }

    if silent {
        // Silent install also self-updates from GitHub when a newer release is published.
        // If checking/downloading fails (offline PC), the embedded version is installed instead.
        if !no_update {
            if let Ok(info) = update::check_for_update(env!("CARGO_PKG_VERSION")) {
                if info.update_available && info.setup_asset.is_some() {
                    if let Ok(dl) = update::download_and_verify_update(&info, &mut |_, _| {}) {
                        let mut cmd = Command::new(&dl.path);
                        cmd.arg("/S").arg("--no-update");
                        if no_autostart {
                            cmd.arg("--no-autostart");
                        }
                        let res = cmd.status();
                        let _ = fs::remove_file(&dl.path);
                        let _ = fs::remove_dir(update::update_temp_dir());
                        match res {
                            Ok(st) if st.success() => std::process::exit(0),
                            Ok(st) => {
                                let code = st.code().unwrap_or(1);
                                msg(
                                    &format!(
                                        "Установщик обновления {} завершился с кодом {code}. Повторите установку или проверьте подключение к интернету.",
                                        info.latest_version
                                    ),
                                    true,
                                );
                                std::process::exit(code.max(1));
                            }
                            Err(e) => {
                                msg(
                                    &format!(
                                        "Не удалось запустить установщик обновления {}: {e}",
                                        info.latest_version
                                    ),
                                    true,
                                );
                                std::process::exit(1);
                            }
                        }
                    }
                }
            }
        }
        if let Err(e) = install(!no_autostart) {
            msg(&format!("Ошибка установки:\n{e}"), true);
            std::process::exit(1);
        }
        return Ok(());
    }

    let _ = slint::BackendSelector::new().renderer_name("software".into()).select();
    let ui = InstallerWindow::new()?;
    let latest: SharedUpdate = Arc::new(Mutex::new(None));
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    ui.set_already_installed(common::is_installed());
    ui.set_update_title("Проверка обновлений на GitHub…".into());
    ui.set_update_detail(format!("Репозиторий: {}", update::github_repo()).into());

    {
        let ui_weak = ui.as_weak();
        ui.on_cancel(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let _ = ui.hide();
            }
            let _ = slint::quit_event_loop();
        });
    }
    {
        let ui_weak = ui.as_weak();
        let latest = latest.clone();
        ui.on_recheck_updates(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if ui.get_busy() {
                return;
            }
            *latest.lock().unwrap() = None;
            ui.set_update_state(0);
            ui.set_latest_version("".into());
            ui.set_update_title("Проверка обновлений на GitHub…".into());
            ui.set_update_detail(format!("Репозиторий: {}", update::github_repo()).into());
            spawn_update_check(ui.as_weak(), latest.clone());
        });
    }
    {
        let latest = latest.clone();
        ui.on_open_release(move || {
            let url = latest
                .lock()
                .unwrap()
                .as_ref()
                .map(|i| i.html_url.clone())
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| {
                    format!("https://github.com/{}/releases/latest", update::github_repo())
                });
            update::open_url(&url);
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_uninstall(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if ui.get_busy() {
                return;
            }
            if !confirm("Удалить Snipping.T полностью?\n\nБудут удалены файлы, задача автозапуска, запись в реестре, настройки и временные файлы.") {
                return;
            }
            ui.set_busy(true);
            ui.set_status("Удаление…".into());
            let ui_weak2 = ui.as_weak();
            std::thread::spawn(move || {
                uninstall_interactive_from_setup();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak2.upgrade() {
                        ui.set_busy(false);
                        ui.set_already_installed(false);
                        ui.set_status("Программа удалена".into());
                        msg("Snipping.T полностью удалён — файлы, задачи, реестр и настройки очищены.", false);
                        let _ = ui.hide();
                    }
                    let _ = slint::quit_event_loop();
                });
            });
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_install(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if ui.get_busy() {
                return;
            }
            let autostart = ui.get_autostart();
            ui.set_busy(true);
            ui.set_status("Установка…".into());
            let ui_weak2 = ui.as_weak();
            std::thread::spawn(move || {
                let result = install(autostart);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak2.upgrade() else { return };
                    ui.set_busy(false);
                    match result {
                        Ok(()) => {
                            ui.set_status("Готово! Snipping.T установлен и запущен.".into());
                            ui.set_already_installed(true);
                            let _ = ui.hide();
                            msg(
                                "Snipping.T установлен и запущен.\n\n• Редактор: Win+Shift+S\n• Быстрая копия в буфер: PrintScreen\n• Настройки: Win+Shift+O\n\nУдалить программу без следов можно в «Параметры → Приложения → Установленные приложения» или файлом SnippingT-Uninstall.exe в папке установки.",
                                false,
                            );
                            let _ = slint::quit_event_loop();
                        }
                        Err(e) => {
                            ui.set_status(format!("Ошибка: {e}").into());
                            msg(&format!("Ошибка установки:\n{e}"), true);
                        }
                    }
                });
            });
        });
    }
    {
        let ui_weak = ui.as_weak();
        let latest = latest.clone();
        ui.on_install_update(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if ui.get_busy() {
                return;
            }
            let info = latest.lock().unwrap().clone();
            let Some(info) = info else { return };
            if info.setup_asset.is_none() {
                update::open_url(&info.html_url);
                return;
            }
            let autostart = ui.get_autostart();
            ui.set_busy(true);
            ui.set_status(format!("Скачивание обновления {}…", info.latest_version).into());
            let ui_weak2 = ui.as_weak();
            std::thread::spawn(move || {
                let ver = info.latest_version.clone();
                let ui_progress = ui_weak2.clone();
                let mut last_pct = u32::MAX;
                let mut progress = |done: u64, total: Option<u64>| {
                    if let Some(total) = total.filter(|t| *t > 0) {
                        let pct = ((done.saturating_mul(100) / total).min(100)) as u32;
                        if pct != last_pct {
                            last_pct = pct;
                            let text = format!("Скачивание обновления {ver}… {pct}%");
                            let ui_progress = ui_progress.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = ui_progress.upgrade() {
                                    ui.set_status(text.into());
                                }
                            });
                        }
                    }
                };
                let outcome = match update::download_and_verify_update(&info, &mut progress) {
                    Ok(dl) => {
                        let text = format!("Запуск установщика {ver}…");
                        let ui_start = ui_weak2.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_start.upgrade() {
                                ui.set_status(text.into());
                            }
                        });
                        let mut cmd = Command::new(&dl.path);
                        cmd.arg("/S").arg("--no-update");
                        if !autostart {
                            cmd.arg("--no-autostart");
                        }
                        let res = cmd
                            .status()
                            .map_err(|e| format!("Не удалось запустить установщик обновления: {e}"));
                        let _ = fs::remove_file(&dl.path);
                        let _ = fs::remove_dir(update::update_temp_dir());
                        res
                    }
                    Err(e) => Err(e),
                };
                let ui_done = ui_weak2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_done.upgrade() else { return };
                    ui.set_busy(false);
                    match outcome {
                        Ok(st) if st.success() => {
                            ui.set_status(format!("Snipping.T обновлён до версии {ver}.").into());
                            let _ = ui.hide();
                            msg(&format!("Snipping.T обновлён до версии {ver} и запущен."), false);
                            let _ = slint::quit_event_loop();
                        }
                        Ok(st) => {
                            let code = st.code().unwrap_or(-1);
                            ui.set_status(format!("Установщик обновления завершился с кодом {code}.").into());
                            msg(
                                &format!(
                                    "Не удалось установить обновление {ver} (код {code}).\nПопробуйте ещё раз или откройте страницу релиза на GitHub."
                                ),
                                true,
                            );
                        }
                        Err(e) => {
                            ui.set_status("Не удалось скачать обновление".into());
                            msg(
                                &format!(
                                    "Не удалось скачать или запустить обновление {ver}:\n{e}\n\nПроверьте подключение к интернету и попробуйте ещё раз."
                                ),
                                true,
                            );
                        }
                    }
                });
            });
        });
    }

    spawn_update_check(ui.as_weak(), latest.clone());
    ui.show()?;
    center_setup_window(&ui);
    slint::run_event_loop()
}
