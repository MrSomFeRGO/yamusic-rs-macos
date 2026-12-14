<div align="center">

<img src="docs/logo.png" width="112" height="112" alt="">

# Яндекс Музыка RS для macOS

Неофициальный клиент Яндекс Музыки на Rust: тот же интерфейс, но один процесс и в разы меньше
памяти, чем у Electron.

[![Релиз](https://img.shields.io/github/v/release/MrSomFeRGO/yamusic-rs-macos?label=%D1%80%D0%B5%D0%BB%D0%B8%D0%B7&color=ffd60a&labelColor=1c1c1f)](https://github.com/MrSomFeRGO/yamusic-rs-macos/releases/latest)
[![Скачиваний](https://img.shields.io/github/downloads/MrSomFeRGO/yamusic-rs-macos/total?label=%D1%81%D0%BA%D0%B0%D1%87%D0%B8%D0%B2%D0%B0%D0%BD%D0%B8%D0%B9&color=2b2b30&labelColor=1c1c1f)](https://github.com/MrSomFeRGO/yamusic-rs-macos/releases)
[![Звёзды](https://img.shields.io/github/stars/MrSomFeRGO/yamusic-rs-macos?label=%D0%B7%D0%B2%D1%91%D0%B7%D0%B4&color=2b2b30&labelColor=1c1c1f)](https://github.com/MrSomFeRGO/yamusic-rs-macos/stargazers)

<a href="https://github.com/MrSomFeRGO/yamusic-rs-macos/releases/latest/download/yamusic-rs-universal.dmg"><img height="40" alt="Скачать для macOS" src="https://img.shields.io/badge/macOS-%D1%81%D0%BA%D0%B0%D1%87%D0%B0%D1%82%D1%8C%20.dmg-ffd60a?style=for-the-badge&logo=apple&logoColor=white&labelColor=1c1c1f"></a>

<br><br>

<img src="docs/compare.gif" width="100%" alt="Шторка: слева официальное приложение, справа Яндекс Музыка RS. Страницы альбома и исполнителя в светлой и тёмной теме">

<sub>Слева официальное приложение, справа RS. Аккаунт, страница и момент одни и те же.</sub>

</div>

<br>

**Только macOS.** Этот репозиторий — форк [SpolzerMod/yamusic-rs](https://github.com/SpolzerMod/yamusic-rs):
здесь собирается и поддерживается только версия для macOS — один Universal `.app` для Apple Silicon
и Intel. Для Windows, Linux и Android идите в [оригинальный репозиторий](https://github.com/SpolzerMod/yamusic-rs):
там сборки и инструкции для этих систем.

RS повторяет официальное приложение до пикселя, с теми же шрифтами, цветами и страницами, но написана
на Rust и рисует окно сама, без Electron и его процессов. Проект неофициальный и с Яндексом не связан:
нужен ваш аккаунт Яндекса, а для полных треков — Плюс, как и в официальном приложении. Интерфейс на
русском, английском, узбекском или казахском, тоже как в официальном.

## Что умеет

Всё, к чему вы привыкли в официальном приложении: «Моя волна», коллекция, поиск, подкасты и книги,
текст песни, эквалайзер, мини-плеер. Плюс то, чего там нет:

- классическое оформление, как в старом приложении из Microsoft Store, со своим «Радио»;
- скачивание треков в обычные файлы с обложкой и тегами, по папкам «Исполнитель/Альбом»;
- режим «Лёгкий» без анимаций;
- статус «Слушает …» в Discord.

<img src="docs/lyrics.gif" width="100%" alt="Полноэкранный плеер RS: обложка слева, справа текст песни прокручивается вместе с треком">

## Установка

1. Скачайте [`yamusic-rs-universal.dmg`](https://github.com/MrSomFeRGO/yamusic-rs-macos/releases/latest/download/yamusic-rs-universal.dmg)
   из [релизов](https://github.com/MrSomFeRGO/yamusic-rs-macos/releases/latest), откройте и перетащите
   «Яндекс Музыка RS» в «Программы».
2. Запустите. Приложение покажет код: введите его на [ya.ru/device](https://ya.ru/device).

Нужен macOS 12 или новее, сборка Universal работает и на Apple Silicon, и на Intel.

Платной подписи Apple у сборки нет, поэтому при первом запуске macOS её заблокирует. Разрешите запуск
в «Настройки → Конфиденциальность и безопасность» кнопкой «Открыть всё равно» либо один раз снимите
карантин:

```bash
xattr -cr "/Applications/Яндекс Музыка RS.app"
```

## Обновления

Приложение само проверяет новые версии и берёт их из релизов
[`MrSomFeRGO/yamusic-rs-macos`](https://github.com/MrSomFeRGO/yamusic-rs-macos/releases). Кнопка
«Обновить» скачивает `yamusic-rs-macos-universal.zip`, сверяет SHA-256 с релизом, заменяет `.app`
и перезапускает приложение. Если папка приложения закрыта для записи, обновление не установится:
приложение покажет ошибку, и тогда его можно заменить вручную — скачать DMG из релизов.

## Особенности macOS

- **Рендерер.** По умолчанию используется `skia-software` для минимального расхода памяти.
  Чтобы включить Metal, запустите приложение с `YAMUSIC_RENDERER=skia`.
- **Системные медиа-функции.** Now Playing в Пункте управления, медиа-клавиши и кнопки на наушниках
  работают через системные API, а не через имитацию нажатий.
- **Мини-плеер в строке меню.** Обложка, название трека и кнопки: пауза, следующий и предыдущий.
  Окно можно закрыть — приложение продолжит играть, а вернуть его можно из меню или щелчком по
  значку в Dock.
- **Хранение токенов.** Токены входа и обновления лежат в `config.json` с правами `0600`
  (чтение и запись только для владельца).
- **Системный светофор.** Нативные кнопки закрытия, сворачивания и разворота, как у остальных окон
  macOS, а не нарисованные.

## Где что лежит

| | |
| :--- | :--- |
| Настройки и лог | `~/Library/Application Support/yamusic-rs/`, лог — `log.txt` |
| Кэш | `~/Library/Caches/yamusic-rs/` |
| Токены | `~/Library/Application Support/yamusic-rs/config.json`, права `0600` |
| Скачанные треки | `~/Music/Яндекс Музыка` |

## Вопросы

#### Это безопасно? Куда уходит мой токен?

Вход идёт по коду через ya.ru/device. Токены хранятся открытым текстом в `config.json` с правами
`0600` и отправляются только на `yandex.ru` и `yandex.net`. Ещё приложение ходит на GitHub за
обновлениями и в Discord на этом же компьютере, если включён статус. Телеметрии нет. Подробности
и как отозвать токен — в [SECURITY.md](SECURITY.md#как-устроена-защита).

#### Как проверить, что .app собран из этих исходников?

Релизы собирает GitHub Actions из кода тега, руками ничего не загружается. SHA-256 файлов печатается
в логе сборки (шаг «SHA-256»): сверьте с ним скачанный файл.

```bash
shasum -a 256 ~/Downloads/yamusic-rs-universal.dmg
```

#### Почему так мало памяти?

Оригинал — это сайт в Chromium с отдельными процессами под окно, страницу, видеокарту и звук. RS —
обычная программа: интерфейс на [Slint](https://slint.dev) по умолчанию рисует программная
[Skia](https://skia.org).

#### Как включить классическое оформление?

«Настройки → Интерфейс → Классический». Вход, коллекция и настройки у обоих оформлений общие.

#### Можно запускать сразу в строке меню?

Да, `open -a "Яндекс Музыка RS" --args --tray`. Второй запуск не открывает вторую копию, а показывает
уже открытое окно.

#### Что-то сломалось

Лог лежит в `~/Library/Application Support/yamusic-rs/log.txt`. API Яндекса неофициальный и иногда
меняется. С проблемой именно macOS-сборки — [issue](https://github.com/MrSomFeRGO/yamusic-rs-macos/issues/new/choose)
в этом репозитории; если ошибка повторяется в оригинале на другой системе — в
[issues апстрима](https://github.com/SpolzerMod/yamusic-rs/issues/new/choose).

## Как помочь

Нашли ошибку или расхождение с оригиналом — откройте [issue](https://github.com/MrSomFeRGO/yamusic-rs-macos/issues/new/choose).
Если дело в безопасности токена или обновлений, пишите не в issue, а через
[Report a vulnerability](https://github.com/MrSomFeRGO/yamusic-rs-macos/security/advisories/new).

Хотите прислать код — всё про сборку и pull request в [CONTRIBUTING.md](CONTRIBUTING.md). Общие для
всех платформ правки лучше отправлять в [апстрим](https://github.com/SpolzerMod/yamusic-rs): так они
попадут и в macOS-сборку.

RS бесплатный и без рекламы. Если пригодился, можно поддержать оригинального автора через
[CloudTips](https://pay.cloudtips.ru/p/befb620d) или просто поставить звезду.

## Разработка

```bash
git clone https://github.com/MrSomFeRGO/yamusic-rs-macos
cd yamusic-rs-macos
cargo run-fast
```

Нужен Rust 1.95+ и инструменты Xcode (`xcode-select --install`). Universal `.app`, `.dmg` и ZIP для
автообновления собирает `./tools/macos.sh --universal`, результат — в `target/macos`. Подробно —
в [CONTRIBUTING.md](CONTRIBUTING.md).

- `crates/core` — ядро без интерфейса: API Яндекса, плеер, звук, кэш и настройки;
- `src/` и `ui/` — окно и системный слой macOS, включая Now Playing и мини-плеер в строке меню;
- `packaging/macos` и `tools/macos.sh` — `Info.plist`, значок, сборка `.app` и `.dmg`.

Интерфейс не рисовали на глаз: цвета и размеры сняты из CSS оригинала скриптами в `tools/`, новые
экраны сверяются с ним попиксельно. Как устроен код — в [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Благодарности

Весь оригинальный проект — интерфейс, ядро, сборки для Windows, Linux и Android — сделал
[Spolzer](https://github.com/SpolzerMod) в репозитории
[SpolzerMod/yamusic-rs](https://github.com/SpolzerMod/yamusic-rs). Этот форк лишь добавляет сборку
и системную интеграцию для macOS.

## Лицензия

Код под [GNU GPL 3.0](LICENSE): его можно использовать, менять и раздавать, но изменённая версия
должна выходить под той же лицензией и с исходниками. Copyright © 2026 Spolzer. Copyright © 2026
участники macOS-форка.

Шестерёнка в логотипе — логотип Rust от Rust Foundation, лицензия
[CC-BY 4.0](https://creativecommons.org/licenses/by/4.0/). Шрифты, иконки и словари Яндекса в репозиторий
не входят: RS берёт их с вашего компьютера или с music.yandex.ru.
