#![cfg_attr(windows, windows_subsystem = "windows")]

mod common;

use common::{
    confirm, install_dir, msg, schedule_self_delete_dir, uninstall_common_steps,
};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let silent = args.iter().any(|a| {
        a.eq_ignore_ascii_case("/S")
            || a.eq_ignore_ascii_case("/SILENT")
            || a.eq_ignore_ascii_case("--silent")
            || a.eq_ignore_ascii_case("/Q")
    });

    if !silent {
        let ok = confirm(
            "Удалить Snipping.T полностью?\n\nБудут удалены программа, задача автозапуска, настройки и временные файлы, а также восстановлены изменённые ранее системные параметры.",
        );
        if !ok {
            return;
        }
    }

    let snip_restored = uninstall_common_steps();

    let dir = install_dir();
    // The uninstaller itself lives inside `dir`, so a detached helper deletes `dir` (and this
    // exe) as soon as this process exits.
    schedule_self_delete_dir(&dir);

    if !silent {
        let extra = if snip_restored {
            "Встроенный Snipping Tool Windows восстановлен."
        } else {
            "Права доступа к системному оверлею Windows восстановлены. Пакет Snipping Tool ранее был удалён старым установщиком и не найден на диске — при необходимости скачайте его бесплатно из Microsoft Store (или системный Win+Shift+S уже работает)."
        };
        msg(
            &format!(
                "Snipping.T полностью удалён.\n\nФайлы программы и папка установки, запись в списке программ, автозагрузка, задача планировщика, ярлык и настройки удалены. {extra}"
            ),
            false,
        );
    }
    // Exit promptly so the deferred folder removal can complete immediately.
    std::process::exit(0);
}
