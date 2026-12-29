# Snipping.T

Лёгкая программа для скриншотов под Windows (Rust + Slint): редактор скриншотов, быстрая копия в буфер обмена, настраиваемые горячие клавиши.

## Скачать

Последний установщик — в разделе [Releases](../../releases/latest):

- `SnippingT-Setup.exe` — установщик (запрашивает права администратора);
- `SnippingT-Uninstall.exe` — отдельный деинсталлятор (полное удаление без следов);
- `SnippingT-Setup.exe.sha256` — контрольная сумма SHA-256 установщика.

Установка из командной строки (тихий режим):

```powershell
SnippingT-Setup.exe /S
```

Флаги: `/S` (тихо, без окон), `/uninstall` (удалить), `--no-autostart` (не создавать задачу автозапуска), `--no-update` (не проверять обновления).

## Автообновление

`SnippingT-Setup.exe` при запуске сам проверяет последний релиз на GitHub (`bxtrxyxl/SnippingT`):

- в окне установщика показывается карточка обновлений с кнопками «Обновить» и «Страница релиза»;
- в тихом режиме (`/S`) установщик скачивает и запускает свежий установщик с `/S --no-update`, а при отсутствии сети просто ставит встроенную версию;
- скачанный файл проверяется по SHA-256 (из `digest` релиза на GitHub или из ассета `SnippingT-Setup.exe.sha256`);
- если GitHub API недоступен или исчерпан лимит запросов, тег последнего релиза определяется через редирект `github.com/<repo>/releases/latest`.

Репозиторий можно переопределить переменной окружения `SNIPPINGT_GITHUB_REPO` (`owner/name`) во время сборки или запуска.

## Сборка

Требуются Rust (MSVC toolchain) и Windows PowerShell.

```powershell
.\build-release.ps1            # тесты + сборка + dist\
.\build-release.ps1 -Offline   # то же, но без обращения к сети (cargo --offline)
```

Результат: `dist\SnippingT-Setup.exe`, `dist\SnippingT-Uninstall.exe`, `dist\SnippingT-Setup.exe.sha256`.

## Релиз

Пуш тега вида `vX.Y.Z` запускает workflow `.github/workflows/release.yml`: он собирает артефакты и публикует GitHub Release с установщиком, деинсталлятором и `.sha256`.

Версия задаётся в `Cargo.toml` и `installer/Cargo.toml` (должны совпадать).
