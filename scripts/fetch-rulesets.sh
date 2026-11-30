#!/usr/bin/env bash
# Кладёт актуальный набор «Заблокировано в РФ» в assets/rulesets, чтобы он
# попал в сборку (десктоп копирует *.srs рядом с exe → первый запуск работает
# без сети и без туннеля).
#
# Почему через SSH, а не по HTTP: раздача закрыта ключом подписки и списком
# наших выходных IP, уборочной машине она недоступна по дизайну.
#
#   bash scripts/fetch-rulesets.sh                 # через RU (по умолчанию)
#   HOST=root@1.2.3.4 bash scripts/fetch-rulesets.sh
set -euo pipefail

HOST="${HOST:-sub-panel-ru-1}"
TAG="${TAG:-rkn-ru}"
# На хосте файлы лежат под «ассетными» именами (rkn.bin), чтобы их нельзя было
# принять за что-то осмысленное; тег внутри набора — `rkn-ru`.
REMOTE_FILE="${REMOTE_FILE:-rkn.bin}"
DEST="${DEST:-assets/rulesets/geosite-$TAG.srs}"

mkdir -p "$(dirname "$DEST")"
tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT

echo "==> забираю $TAG ($REMOTE_FILE) с $HOST"
ssh "$HOST" "cat /var/www/rulesets/$REMOTE_FILE" > "$tmp"
size=$(wc -c < "$tmp")
if [[ "$size" -lt 1000000 ]]; then
  echo "файл слишком мал ($size байт) — похоже, на хосте его нет" >&2
  exit 1
fi
mv "$tmp" "$DEST"
echo "==> $DEST: $size байт"
