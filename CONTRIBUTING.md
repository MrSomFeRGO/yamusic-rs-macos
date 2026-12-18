# Как помочь проекту

Как собрать RS, проверить правку и оформить pull request. Помогать можно и без кода: подробный отчёт
об ошибке или скриншоты «оригинал и RS» при одинаковом размере окна — через
[issues](https://github.com/MrSomFeRGO/yamusic-rs-macos/issues/new/choose).

Этот форк поддерживает сборку для macOS на основе [SpolzerMod/yamusic-rs](https://github.com/SpolzerMod/yamusic-rs).

## Главное правило

RS — копия официального приложения, только лёгкая. Поэтому:

- **Интерфейс один в один.** Размеры, цвета, шрифты и анимации берутся из оригинала, а не придумываются.
  Если правка делает «лучше, чем у Яндекса», это уже не копия.
- **Лёгкость важнее красоты.** Память и процессор — главная причина, по которой RS существует. Всё, что
  заметно добавляет к ним, обсуждается заранее.
- **Ассеты Яндекса не раздаём.** Шрифты, иконки, логотипы и словари в репозиторий не кладутся: приложение
  берёт их у установленного оригинала или с music.yandex.ru.

Новую возможность, которой нет в оригинале, или крупную переделку сначала обсудите
в [issues форка](https://github.com/MrSomFeRGO/yamusic-rs-macos/issues). Так правка не упрётся
в «спасибо, но нет» после недели работы.

## Подготовка

Нужен Rust 1.95 или новее:

```bash
rustup update stable
git clone https://github.com/MrSomFeRGO/yamusic-rs-macos
cd yamusic-rs-macos
```

<details>
<summary><b>Windows</b></summary>

<br>

Нужны [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) с компонентом
«Разработка классических приложений на C++» (MSVC и Windows SDK: из SDK берётся `rc.exe` для значка
и описания exe).

</details>

<details>
<summary><b>Linux</b></summary>

<br>

Нужны компилятор C и заголовки библиотек.

Debian, Ubuntu, Mint:

```bash
sudo apt install build-essential pkg-config libasound2-dev libfontconfig1-dev libfreetype-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libx11-dev libx11-xcb-dev libxcursor-dev libxi-dev libxrandr-dev
```

Fedora:

```bash
sudo dnf install gcc gcc-c++ make pkgconf-pkg-config alsa-lib-devel fontconfig-devel freetype-devel wayland-devel libxkbcommon-devel libxkbcommon-x11-devel libX11-devel libXcursor-devel libXi-devel libXrandr-devel
```

Arch:

```bash
sudo pacman -S --needed base-devel alsa-lib fontconfig freetype2 wayland libxkbcommon libxkbcommon-x11 libx11 libxcursor libxi libxrandr
```

Пакеты собираются из готового бинарника: `cargo deb --no-build` ([cargo-deb](https://github.com/kornelski/cargo-deb)),
`cargo generate-rpm` ([cargo-generate-rpm](https://github.com/cat-in-136/cargo-generate-rpm)) и `tools/appimage.sh`.
В апстриме Linux-пакеты собираются на Ubuntu 22.04: собранное на более новой системе потребует её версию glibc.

</details>

<details>
<summary><b>macOS</b></summary>

<br>

Нужны инструменты Xcode: компилятор C и линкер.

```bash
xcode-select --install
cargo run-fast                               # запустить приложение
tools/macos.sh --universal                   # Universal .app и .dmg для Apple Silicon и Intel
```

`tools/macos.sh --universal` сам собирает оба бинарника и склеивает их в один; `--no-build` возьмёт
уже собранные, `--no-dmg` оставит только `.app`. Без `SIGN_IDENTITY` приложение подписывается ad-hoc —
этого хватает для проверки, но не для раздачи. Результат лежит в `target/macos`.

</details>

<details>
<summary><b>Если Skia не скачивается</b></summary>

<br>

`skia-bindings` при сборке скачивает готовые бинарники Skia. Если не получается (корпоративный прокси,
ошибка curl), скачайте архив для своей системы с
[rust-skia/skia-binaries](https://github.com/rust-skia/skia-binaries/releases) и укажите путь:

```bash
SKIA_BINARIES_URL=file:///путь/к/skia.tar.gz cargo build --release
```

На Windows путь пишется как `file://C:/путь/к/skia.tar.gz`.

</details>

## Быстрый цикл

Релизный профиль собирается с LTO, первая сборка занимает 5–10 минут. Для работы есть профиль `fast`
и короткие команды:

```bash
cargo run-fast   # запустить приложение
cargo lint       # clippy по всему воркспейсу, предупреждения считаются ошибками
cargo tests      # тесты ядра и десктопа
```

Перед pull request `cargo lint` и `cargo tests` должны проходить без ошибок. CI прогоняет их же
на macOS и собирает Universal `.app`, `.dmg` и `.zip`, их можно скачать из артефактов прогона.

Лог приложения пишется в `%APPDATA%\yamusic-rs\log.txt` (на Linux `~/.config/yamusic-rs/log.txt`,
на macOS `~/Library/Application Support/yamusic-rs/log.txt`), в debug-сборке он дублируется в консоль.

## Где что лежит

| Папка | Что там |
| :--- | :--- |
| `crates/core` | Ядро без интерфейса: API Яндекса, звук, плеер, очередь, кэш, настройки. Его используют и десктоп, и Android. |
| `src/gui` | Связь окна с ядром: страницы, меню, модальные окна, состояние интерфейса. |
| `src/platform` | Системный слой: трей, медиаклавиши, MPRIS, Now Playing и меню-бар macOS, автозапуск, хранение токена. |
| `ui` | Интерфейс на Slint. `classic*.slint` — классическое оформление. |
| `android` | Оболочка для Android поверх того же ядра. |
| `vendor` | Slint с нашими правками выделения текста, отличия — в `vendor/slint-1.19.1.patch`. |
| `tools` | Скрипты: снятие палитры и темы с оригинала, сборка AppImage, APK и macOS. |
| `packaging` | Ярлык, значки, `PKGBUILD` для Linux и `Info.plist` для macOS. |

Подробная карта модулей и путь данных от клика до звука — в [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
Там же по шагам разобрано, [как добавить новую страницу](docs/ARCHITECTURE.md#новая-страница-от-запроса-до-экрана):
от запроса к Яндексу до компонента на экране.

Куда идти с типичными задачами:

- **Сломался запрос после обновления Яндекса** — `crates/core/src/api/client.rs` или разбор ответа
  в `crates/core/src/api/`.
- **Логика, расчёты, форматирование** — в ядро `crates/core` и обязательно с тестом. В `src/gui` остаётся
  только связь с окном.
- **Новый блок на главной** — тип блока в `crates/core/src/api/landing.rs`, компонент в `ui/landing.slint`.
- **Цвета и размеры темы** — `ui/theme.slint` и `crates/core/src/data/palette.rs` руками не правятся,
  их генерируют `tools/gen_theme.py` и `tools/gen_palette.py` из CSS оригинала.

## Как пишется код

Стиль — [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/) и то, как написан соседний
код. Если в файле принято по-другому, делайте как в файле.

- **Без лишнего.** Никаких абстракций «на будущее», обёрток над одной функцией и проверок «на всякий
  случай». Чем меньше кода, тем лучше.
- **Ошибки** — через `Res<T> = Result<T, String>` и `?`. Текст ошибки короткий, по-русски, без точки
  в конце: `"нет токена"`.
- **Типы:** `enum` вместо пары `bool`, `&str` и `&[T]` в аргументах, поток вместо чтения файла целиком.
- **Комментарии** — по [нормам Rust](https://doc.rust-lang.org/rustdoc/how-to-write-documentation.html), но по-русски и без воды.
- **Интерфейс** обращается к пользователю на «вы», тексты берутся из словарей оригинала, где они есть.
- **Зависимости** добавляются только при настоящей необходимости: каждая видна в размере exe.

## Сверка с оригиналом

Экраны не рисуются на глаз. Порядок такой:

1. Размеры, цвета и отступы берутся из CSS оригинала. Его `app.asar` распаковывается командой
   `npx @electron/asar extract app.asar app`.
2. Оригинал запускается с `--remote-debugging-port`, через DevTools Protocol снимаются размеры элементов
   и скриншот окна 1280×800.
3. Окно RS того же размера сравнивается с ним попиксельно, в светлой и в тёмной теме.

Для классического оформления эталон — приложение из Microsoft Store версии 4.54.

К pull request, который меняет интерфейс, приложите скриншоты «оригинал и RS» при одинаковом размере окна.

## Коммиты и pull request

- **Одна правка — один pull request.** Исправление бага и рефакторинг соседнего кода — это два PR.
- **Ветка** — от свежего `main`, название любое понятное: `fix-wave-pause`.
- **Описание PR** — по-русски. PR вливается одним коммитом, его заголовок поставит мейнтейнер.
- **Если правка закрывает issue**, напишите в описании PR `Closes #N`.
- Промежуточные коммиты внутри PR можно не причёсывать.

Что происходит после отправки:

1. CI собирает правку на macOS. Если он красный, посмотрите лог: чаще всего это clippy.
2. Мейнтейнер смотрит код и, если нужно, просит поправить. Проект ведёт один человек в свободное время,
   так что ответ может занять несколько дней.
3. После вливания правка попадает в ближайший релиз, а вы — в список участников в заметках к нему.

## Android

Нужны Android SDK и NDK r30 или новее: Skia из Slint 1.19 собрана под libc++ из NDK r30, со старым NDK
APK падает при запуске. Путь к SDK берётся из `ANDROID_HOME`.

```powershell
cd android
.\build.ps1 -Fast -Install                   # x86_64 для эмулятора и сразу поставить через adb
.\build.ps1 -Abi arm64-v8a                   # для телефона
```

Отладочная сборка подписывается отладочным ключом. Минимальная версия — Android 8 (API 26).

## Релиз

Релиз собирает [`.github/workflows/build.yml`](.github/workflows/build.yml) из тега `macos-vX.Y.Z-N`.
Версия `X.Y.Z` должна совпадать с `Cargo.toml`, а `N` задаёт номер сборки для этой версии.
Перед созданием тега `macos-vX.Y.Z-N` добавьте в [CHANGELOG.md](CHANGELOG.md) секцию
`## [X.Y.Z-N] — ГГГГ-ММ-ДД`. Под заголовками `### Добавлено` и `### Исправлено` опишите
изменения пунктами `- ...` на русском, без встроенных ссылок и форматирования. CI проверяет,
что в секции есть хотя бы один пункт, и переносит её в заметки релиза.
Встроенное обновление на macOS ищет в релизе файл с именем `yamusic-rs-macos-universal.zip`.

---

Участвуя в проекте, вы соглашаетесь с [правилами общения](CODE_OF_CONDUCT.md), а ваш код выходит
под лицензией проекта, [GNU GPL 3.0](LICENSE).
