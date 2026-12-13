# WTPN на Rust · Webterrorist419

**Автор исходного проекта — [plushkin](https://github.com/plushkinv).** [Исходный проект](https://github.com/plushkinv/YadrenoVPN) · [Стабильная ветка](https://github.com/Webterrorist419/WTPN/tree/main).

[Скачать предварительную сборку Linux x86-64 и SHA-256](https://github.com/Webterrorist419/WTPN/releases/tag/rust-v0.1.0-beta.3) · [Установка, обновление, настройки, диагностика и откат](RUST.md)

Ветка `rust-port` содержит сервер на Rust. Один исполняемый файл обслуживает Telegram-бота, сайт, Mini App, SQLite, 3x-ui и платежи. Интерфейс и 15 переводов встроены в сборку. Администрирование ведётся по-русски. Python, Node.js и инструменты сборки на сервере не требуются.

### Установка одной командой

На Debian или Ubuntu x86-64 с systemd запустите [установщик с русским меню](install.sh). Это предварительная версия для отдельного тестового экземпляра.

```bash
curl -fsSL https://raw.githubusercontent.com/Webterrorist419/WTPN/rust-v0.1.0-beta.3/install.sh -o wtpn-install.sh && sudo bash wtpn-install.sh
```

Если вы вошли как root, уберите `sudo`. Выберите **1 — Установить экземпляр**, введите имя и нажмите **Enter** на вопрос о теге. Установщик скачает готовую сборку, проверит SHA-256 и настроит автозапуск. Для повторного открытия меню из того же каталога выполните `sudo bash wtpn-install.sh`.

### Установка с ручной проверкой архива

Для испытаний используйте отдельный токен и тестовую 3x-ui. При проверке миграции возьмите копию данных без рабочих ключей интеграций. Старые расширения Python требуют переноса. Перед переходом ознакомьтесь с [ограничениями](RUST.md#ограничения).

```bash
tag=rust-v0.1.0-beta.3
archive=wtpn-x86_64-unknown-linux-musl.tar.gz
url="https://github.com/Webterrorist419/WTPN/releases/download/$tag"
mkdir -m 700 wtpn-test && cd wtpn-test || exit 1
curl -fLsS "$url/$archive" -o "$archive" &&
curl -fLsS "$url/$archive.sha256" -o "$archive.sha256" &&
sha256sum -c "$archive.sha256" &&
tar -xzf "$archive" &&
sudo bash install.sh
```

Выберите установку в меню. Вместо тега укажите каталог `.`, чтобы использовать уже скачанный архив. Скрипт запросит токен, ID администраторов, язык и порт. Состояние службы и последние сообщения доступны через то же меню.

Для разработки и сравнения сохранены исходники прежней реализации. Инструкции по её установке находятся [в документации ветки main](https://github.com/Webterrorist419/WTPN/tree/main).
