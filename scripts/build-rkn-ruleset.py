#!/usr/bin/env python3
"""Собирает rule-set «Заблокировано в РФ» из списка реестра.

Нужен, чтобы full-сборка Android вшивала список: файл (~12 МБ) в git не хранится,
а CI не имеет доступа к нашей закрытой раздаче (`payload.dlspeed.ru` пускает
только наши выходные IP и только с ключом подписки). Поэтому набор строится
прямо на раннере из публичного источника.

Те же шаги, что и в серверном конвейере (`servers/deploy/rulesets/build-rkn.py`
в ProxyProject): почистить список, схлопнуть поддомены, скомпилировать `.srs`.

    python3 scripts/build-rkn-ruleset.py --list /tmp/domains.lst --out /tmp/rkn \
        --sing-box /tmp/sing-box/sing-box
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

DOMAIN_RE = re.compile(r"^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$")
MAX_LEN = 253

# Держать в синхроне с серверным `build-rkn.py` (ProxyProject): это те же
# суффиксы, иначе вшитый в APK набор расходится с тем, что раздаётся. `.market`
# — маркетплейсы аккаунтов: реестр покрывает ~79 доменов зоны, но не `lzt.market`,
# поэтому зона добавлена целиком.
EXTRA_SUFFIXES = ("market",)


def read_domains(path: Path) -> set[str]:
    domains: set[str] = set()
    with path.open(encoding="utf-8", errors="replace") as handle:
        for raw in handle:
            value = raw.strip().strip("\"'").strip().lower().lstrip("*").lstrip(".")
            if not value or value.startswith("#"):
                continue
            if len(value) > MAX_LEN or not DOMAIN_RE.fullmatch(value):
                continue
            domains.add(value)
    return domains


def collapse(domains: set[str]) -> list[str]:
    kept = []
    for domain in domains:
        parts = domain.split(".")
        if any(".".join(parts[index:]) in domains for index in range(1, len(parts) - 1)):
            continue
        kept.append(domain)
    kept.sort()
    return kept


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--list", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--sing-box", required=True, type=Path)
    parser.add_argument("--tag", default="rkn")
    args = parser.parse_args()

    domains = sorted(set(collapse(read_domains(args.list))) | set(EXTRA_SUFFIXES))
    if not domains:
        print("список пуст", file=sys.stderr)
        return 1

    args.out.mkdir(parents=True, exist_ok=True)
    source = args.out / f"{args.tag}.source.json"
    target = args.out / f"{args.tag}.srs"
    source.write_text(
        json.dumps({"version": 1, "rules": [{"domain_suffix": domains}]}, ensure_ascii=False),
        encoding="utf-8",
    )
    subprocess.run(
        [str(args.sing_box.resolve()), "rule-set", "compile", str(source), "-o", str(target)],
        check=True,
    )
    source.unlink(missing_ok=True)
    print(f"{target}: {len(domains)} доменов, {target.stat().st_size} байт")
    return 0


if __name__ == "__main__":
    sys.exit(main())
