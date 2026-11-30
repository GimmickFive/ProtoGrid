# Bundled GeoIP/GeoSite seed

Эти `.srs`-файлы служат стартовым кэшем, если профиль ещё не скачал базы.
Android компилирует их в `libprotogrid_mobile.so`; desktop-пакеты кладут их
рядом с `ProtoGrid.exe` (в macOS — в `Contents/Resources/rulesets`). Они **не
заменяют обновления**: `ruleset::prepare` раз в 7 дней скачивает свежие версии
с тех же URL и сохраняет старую/зашитую копию, если GitHub недоступен.

| Файл | Источник | В git |
|---|---|---|
| `geoip-ru.srs` | <https://raw.githubusercontent.com/SagerNet/sing-geoip/rule-set/geoip-ru.srs> | да |
| `geosite-category-ru.srs` | <https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-category-ru.srs> | да |
| `geosite-rkn-ru.srs` | наша сборка из реестра РКН (`servers/deploy/rulesets/`), ~12 МБ | **нет**, см. ниже |

Лицензия наборов SagerNet — **GNU GPL v3**; список РКН собран нами из публичного
реестра (`antifilter.download`), лицензионных ограничений не несёт. Подробности — в
`THIRD_PARTY_NOTICES.md`.

### Набор РКН вшивается в сборку

Раздача закрыта ключом подписки и списком наших выходных IP, поэтому файл **не
коммитится** (12 МБ бинарника в истории git ни к чему) и забирается перед упаковкой:

```bash
bash scripts/fetch-rulesets.sh      # ssh на RU, кладёт assets/rulesets/geosite-rkn-ru.srs
```

Дальше всё как обычно: `scripts/package-windows.sh` копирует `assets/rulesets/*.srs`
рядом с exe, `macos-bundle.sh` — в `Contents/Resources/rulesets`, и на первом запуске
`seed_bundled_rulesets` перекладывает их в профиль. Без файла сборка работает, но
правило «Заблокированные в РФ» молча не применяется.

**Android**: файл попадает в APK **только full-сборки**. Gradle-задача
`stageRknRuleset` копирует его в `build/generated/rkn-assets/rulesets`, а этот каталог
подключён как assets только флейвора `standard`; `ProtoGridVpnService.seedBundledRuleset`
копирует файл в каталог наборов при старте VPN. **lite** файла не содержит (APK не растёт)
и докачивает список через туннель после первого подключения.

Rust-ядро (`libprotogrid_mobile.so`) одно на оба флейвора, поэтому «вшить в .so» нельзя —
именно из-за этого используется flavor-ассет, а не `include_bytes!`.

Дальнейшие обновления идут **только через туннель** (см. `ruleset::prepare`:
наши наборы качаются через локальный прокси ядра, прямой запрос не делается вовсе).

Обновить слепок вручную:

```bash
curl -fsSL -o geoip-ru.srs \
  https://raw.githubusercontent.com/SagerNet/sing-geoip/rule-set/geoip-ru.srs
curl -fsSL -o geosite-category-ru.srs \
  https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-category-ru.srs
```
