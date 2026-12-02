# Выпуск релиза

Ветка `main` — только релизы и `CHANGELOG.md`. Разработка идёт в `dev`; релиз —
это слияние `dev` в `main` по команде мейнтейнера. Как выбирается номер и что
считается alpha/beta/rc/stable — в [versioning.md](versioning.md). Этот файл
описывает только порядок действий.

## 1. Подготовка версии

1. Определить версию и канал по [versioning.md](versioning.md). Посмотреть
   текущую версию и последний стабильный тег:

   ```bash
   python3 scripts/release-version.py show
   git tag --sort=-creatordate | head -10
   ```

2. Записать версию во все производные файлы одной командой:

   ```bash
   python3 scripts/release-version.py set X.Y.Z[-beta.N]
   ```

   Скрипт обновляет `Cargo.toml` (`[workspace.package].version`), `Cargo.lock`,
   `APP_VERSION`/`VIProductVersion` в `installer/protogrid.nsi`, запасной
   `versionName` в `apps/protogrid-android/app/build.gradle.kts`,
   `softwareVersion` и подпись `#release` на сайте, ссылку «Статус» в README.
   Вручную эти поля не правятся.

3. Если менялся форк — поднять `VERSION` и `LITE_VERSION` в
   `scripts/build-fork.sh` и `ldflags` в `.github/workflows/ci.yml` и
   `.github/workflows/android.yml` (`1.14.4-protogrid.N` /
   `1.14.4-protogrid.N-lite.M`).
4. Добавить запись в `CHANGELOG.md`: секция `## [X.Y.Z] — YYYY-MM-DD`, ссылки
   внизу файла. Для alpha/beta/rc первой строкой указать канал и известные
   ограничения.
5. Обновить README, если изменились возможности, требования или ограничения.
   Текст статуса: «публичная бета» для beta, «release candidate» для rc.
6. Обновить `site/index.html`: блок «Что нового» (`#release`), версию в
   `softwareVersion` и карточки возможностей/платформ, если релиз их затронул.
   Сайт собирается в `_site` скриптом `scripts/build-site.sh`.

## 2. Проверки

```bash
python3 scripts/release-version.py check --tag vX.Y.Z[-beta.N]
cargo fmt --all -- --check
cargo test -p protogrid-core
cargo check -p protogrid-desktop
cargo check -p protogrid-mobile
```

`check` сверяет версию во всех файлах, наличие секции и ссылки в
`CHANGELOG.md` и соответствие тега каналу. Он обязателен до тега; CI повторяет
его на теге через `.github/workflows/android.yml`.

Плюс то же, что делает CI для форка: применить `docs/patches/*.patch` к
`SagerNet/sing-box` `v1.14.4`, прогнать `go test` и `go build`.

## 3. Слияние в main

```bash
git switch dev
git pull --ff-only
git switch main
git merge --no-ff dev -m "release: vX.Y.Z"
```

Слияние только fast-forward-safe: конфликты решаются в `dev`, а не в `main`.

## 4. Сборка артефактов

Windows-пакеты (установщик NSIS + портативный zip):

```bash
rustup target add x86_64-pc-windows-gnu
./scripts/package-windows.sh
```

Ядро форка, если релиз его затрагивает:

```bash
./scripts/build-fork.sh
```

Артефакты складываются в `dist/` и в git не попадают — они прикрепляются к
релизу на GitHub.

### Android APK

Android-клиент собирается workflow `.github/workflows/android.yml` по тегу
`vX.Y.Z[-beta.N]` — вместе с десктопным релизом — или по отдельному тегу
`android-vX.Y.Z[-beta.N]` (например, `android-v0.2.0`). APK прикрепляются к
релизу соответствующего тега. Workflow первым делом выполняет
`release-version.py check --tag`, поэтому расхождение версии или тега
останавливает сборку. Локально можно проверить сборку командой:

```bash
ANDROID_HOME=/path/to/sdk ./scripts/build-android.sh
```

Для подписанного релиза в GitHub Actions должны быть заданы секреты нового
ключа `PROTOGRID_KEYSTORE_BASE64`, `PROTOGRID_KEYSTORE_PASSWORD`,
`PROTOGRID_KEY_ALIAS`, `PROTOGRID_KEY_PASSWORD` и старого ключа
`PROTOGRID_LEGACY_KEYSTORE_BASE64`, `PROTOGRID_LEGACY_KEYSTORE_PASSWORD`,
`PROTOGRID_LEGACY_KEY_ALIAS`, `PROTOGRID_LEGACY_KEY_PASSWORD`. Без них тег
`v*` или `android-v*` завершится ошибкой. Workflow проверяет `apksigner` и
падает, если APK подписан сертификатом `CN=Android Debug`.

> **Ротация подписи.** APK 0.3–0.4.1 подписаны старым debug-ключом. Новые
> релизы подписываются через `apps/protogrid-android/signing/lineage.bin`:
> v1/v2 остаются на старом ключе (Android 8.x), v3 — на новом release-ключе
> (Android 9+). Поэтому обновление поверх установленных версий работает без
> переустановки. Старый ключ и lineage нужно хранить бессрочно.

### Имена файлов для автообновления

Встроенная проверка обновлений читает публичные релизы GitHub, поэтому имена
ассетов важны:

- десктоп — `ProtoGrid-<версия>-windows-x64-setup.exe` и
  `ProtoGrid-<версия>-windows-x64-portable.zip`;
- Android — `ProtoGrid-<версия>-arm64-v8a.apk` (обычное ядро) и
  `ProtoGrid-<версия>-lite-arm64-v8a.apk` (ProtoGrid-core Lite), при сборке
  под эмулятор — `ProtoGrid-<версия>-x86_64.apk` и
  `ProtoGrid-<версия>-lite-x86_64.apk`.

Релиз с ассетами APK может иметь тег `vX.Y.Z` (как в 0.2.1) или
`android-vX.Y.Z`; десктопная проверка теги `android-*` игнорирует. GitHub
отдаёт SHA-256 ассета в поле `digest`, и клиенты сверяют его после загрузки.
Если файла для платформы нет, приложение предлагает открыть страницу релиза.

## 5. Тег и публикация

```bash
TAG="vX.Y.Z[-beta.N]"
VERSION="${TAG#v}"
CHANNEL="$(python3 scripts/release-version.py show | sed -n 's/^channel: //p')"
NOTES="$(mktemp)"
# Для android-v* релиза без десктопа добавьте --android-only.
python3 scripts/release-version.py notes "$VERSION" --mirrors > "$NOTES"

python3 scripts/release-version.py check --tag "$TAG"

git tag -a "$TAG" -m "ProtoGrid $TAG"
git push origin main
git push origin "$TAG"

case "$CHANNEL" in
  alpha|beta|rc) FLAG="--prerelease" ;;
  *)             FLAG="--latest" ;;
esac

SETUP="dist/ProtoGrid-${VERSION}-windows-x64-setup.exe"
ZIP="dist/ProtoGrid-${VERSION}-windows-x64-portable.zip"

# Тег запускает Android-workflow. Создаём релиз сразу, пока APK собираются,
# чтобы workflow прикрепил их к готовому релизу с notes из CHANGELOG.
gh release create "$TAG" "$ZIP" "$SETUP" \
  --title "ProtoGrid $TAG" --notes-file "$NOTES" "$FLAG" \
  || gh release upload "$TAG" "$ZIP" "$SETUP" --clobber
```

`--prerelease` обязателен для alpha, beta и rc: иначе GitHub отдаст их как
latest, а встроенное обновление покажет обычный стабильный апдейт. Стабильный
релиз публикуется без `--prerelease` с `--latest`.

### Зеркала

`notes --mirrors` добавляет в конец тела релиза таблицу публичных
GitHub-прокси (`ghfast.top`, `ghproxy.net`, `gh-proxy.com`) для каждого
ассета. Список задан в `scripts/release-version.py` (`MIRRORS`), те же адреса
подставляются на сайте в блоке «Зеркала для скачивания» из данных GitHub API.
Проверить таблицу без публикации:

```bash
python3 scripts/release-version.py mirrors "$VERSION"
```

Для релиза `android-vX.Y.Z`, где десктопных файлов нет, используйте
`notes "$VERSION" --mirrors --android-only`. Зеркала — сторонние сервисы:
если прокси не отвечает, ссылка на GitHub в том же релизе остаётся основной.

Если Android-workflow успел создать релиз раньше, сработает вторая команда:
она заменит вложения, но не notes. В этом случае notes правятся вручную в
интерфейсе GitHub.

## 6. После релиза

- `dev` продолжает разработку; `main` не трогается до следующего релиза.
- Ссылки в README, `CHANGELOG.md` и релизе должны указывать на `vX.Y.Z`.
- Проверить, что CI зелёный и артефакты скачиваются.
- Проверить `gh release view "$TAG" --json isDraft,isPrerelease,assets`:
  пре-релиз помечен `isPrerelease: true`, stable — `false` и latest.
- Встроенное обновление должно находить новую версию; после беты —
  предлагать stable того же ядра.
