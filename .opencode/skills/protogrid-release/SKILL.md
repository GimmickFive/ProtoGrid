---
name: ProtoGrid Release
description: Assign a ProtoGrid version and channel (alpha, beta, rc, stable), update every versioned file, and publish a verified GitHub release. Use for version bumps, tags, release notes, and publication.
---

# ProtoGrid Release

Нормативные правила: `docs/versioning.md`. Порядок выпуска: `docs/releasing.md`.
Этот скилл — рабочая процедура; при расхождении побеждает доктрина, а
механическую проверку выполняет `scripts/release-version.py`.

## Когда применять

- пользователь просит поднять/назначить версию, выпустить альфу, бету, RC или
  стабильный релиз;
- нужно поставить тег, собрать notes, обновить README/сайт/установщик;
- нужно проверить, что версия согласована перед публикацией.

Не публикуй ничего без явного подтверждения пользователя. Подготовку
(версия, changelog, проверки) можно делать сразу, если пользователь попросил
«сделай релиз», но тег и `gh release` — только после подтверждения.

## 1. Загрузи контекст

Прочитай целиком:

1. `docs/versioning.md` — формат, каналы, критерии alpha/beta/rc/stable.
2. `docs/releasing.md` — ветки, сборка, тег, публикация.
3. `scripts/release-version.py --help` — доступные команды.

Проверь состояние:

```bash
git branch --show-current
git status --short
python3 scripts/release-version.py show
git tag --sort=-creatordate | head -10
```

Работа идёт из `dev`; `main` — только релизы. Если текущая ветка не `dev` и
пользователь не сказал иначе, остановись и спроси.

## 2. Выбери версию и канал

Сравни изменения с **последним стабильным** тегом (`git log <tag>..HEAD`), а
не с последней бетой.

- только исправления → `python3 scripts/release-version.py bump patch`;
- новые возможности → `bump minor`;
- несовместимый формат → `bump major` (до 1.0 — `bump minor` с записью в
  «Изменено»);
- пре-релиз → `prerelease alpha|beta|rc N`; счётчик только растёт, канал
  только вперёд (`alpha → beta → rc → stable`), назад нельзя.

Проверь критерии канала из доктрины. Для beta: объём готов, блокеров нет,
миграции и обновление проверены, ограничения описаны. Для rc: код заморожен,
только блокеры. Если критерии не выполнены, предложи alpha или следующую
бету вместо стабильного релиза.

Покажи пользователю одним блоком:

- текущую версию и последний стабильный тег;
- предлагаемую версию, канал и тег;
- почему именно этот бамп (исправления / функции / несовместимость);
- какие проверки и артефакты будут дальше.

Дождись подтверждения версии перед записью файлов.

## 3. Запиши версию

```bash
python3 scripts/release-version.py set <version>
```

Скрипт обновляет `Cargo.toml`, `Cargo.lock`, `installer/protogrid.nsi`,
`build.gradle.kts`, `site/index.html` и ссылку в `README.md`. Не правь эти
поля руками — иначе `check` поймает расхождение.

Затем вручную:

1. Добавь `## [<version>] — YYYY-MM-DD` в `CHANGELOG.md` (секции
   «Добавлено / Изменено / Исправлено», как в Keep a Changelog).
2. Добавь ссылку `[<version>]: https://github.com/GimmickFive/ProtoGrid/compare/<prev>...v<version>`
   внизу changelog и обнови `[Unreleased]`.
3. Для beta/alpha/rc первой строкой notes напиши канал и известные
   ограничения; для stable — короткое «главное».
4. Обнови README/сайт, если изменились возможности, требования или
   ограничения. Текст статуса в README: «публичная бета» для beta,
   «release candidate» для rc, «патч»/«релиз» для stable.

## 4. Проверь

```bash
python3 scripts/release-version.py check --tag <tag>
cargo fmt --all -- --check
cargo test -p protogrid-core
cargo check -p protogrid-desktop
cargo check -p protogrid-mobile
```

Если менялся форк — дополнительно проверь `docs/patches/*.patch` так же, как
CI, и подними версию форка (`1.14.4-protogrid.N[-lite.M]`) в
`scripts/build-fork.sh`, `.github/workflows/ci.yml`,
`.github/workflows/android.yml`.

`check` обязан быть зелёным. Warning про `--prerelease` — напоминание, а не
ошибка. Не публикуй с ошибками.

## 5. Собери и опубликуй

Сборка:

```bash
./scripts/package-windows.sh      # dist/*.zip, dist/*setup.exe
./scripts/build-android.sh        # при необходимости, локальная проверка
```

Сначала закоммить версию, changelog и правки документации в `dev` и слей
`dev` → `main` (раздел 3 в `docs/releasing.md`). Публикация идёт с `main`
после подтверждения пользователя:

```bash
TAG="$(python3 scripts/release-version.py show | sed -n 's/^tag: //p')"
VERSION="${TAG#v}"
CHANNEL="$(python3 scripts/release-version.py show | sed -n 's/^channel: //p')"
NOTES="$(mktemp)"
python3 scripts/release-version.py notes "$VERSION" > "$NOTES"

python3 scripts/release-version.py check --tag "$TAG"

git switch main
git pull --ff-only
git tag -a "$TAG" -m "ProtoGrid $TAG"
git push origin main
git push origin "$TAG"

case "$CHANNEL" in
  alpha|beta|rc) FLAG="--prerelease" ;;
  *)             FLAG="--latest" ;;
esac

SETUP="dist/ProtoGrid-${VERSION}-windows-x64-setup.exe"
ZIP="dist/ProtoGrid-${VERSION}-windows-x64-portable.zip"

gh release create "$TAG" "$ZIP" "$SETUP" \
  --title "ProtoGrid $TAG" --notes-file "$NOTES" "$FLAG"
```

Тег `v*` запускает Android-workflow. Если он создал релиз раньше, используй
`gh release upload "$TAG" ... --clobber` и поправь notes вручную. Не
перезаписывай тег.

## 6. Проверь результат

```bash
gh release view "$TAG" --json isDraft,isPrerelease,tagName,assets
```

Убедись, что:

- релиз не draft, тег совпадает, версия в notes правильная;
- для alpha/beta/rc стоит `isPrerelease: true`, для stable — `false`;
- ассеты названы по шаблону и скачиваются, digest есть;
- stable помечен latest, пре-релиз — нет;
- встроенное обновление видит новую версию (для stable — и с прошлой беты).

Если что-то не так — исправляй notes/ассеты, но не тег. Ошибку версии
закрывай следующим патчем.

## Быстрая шпаргалка

| Ситуация | Команда |
|---|---|
| текущая версия | `python3 scripts/release-version.py current` |
| канал и тег | `python3 scripts/release-version.py show` |
| следующий патч | `python3 scripts/release-version.py bump patch` |
| первая бета ядра | `python3 scripts/release-version.py prerelease beta 1` |
| записать версию везде | `python3 scripts/release-version.py set 0.7.0-beta.1` |
| проверить тег | `python3 scripts/release-version.py check --tag v0.7.0-beta.1` |
| notes для gh | `python3 scripts/release-version.py notes 0.7.0-beta.1` |

Запрещено: тег без `check`, пре-релиз без `--prerelease`, stable без
`--latest`, повторное использование или перезапись тега, ручная правка
версии в одном файле из списка.
