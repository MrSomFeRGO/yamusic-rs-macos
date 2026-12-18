#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 || ! $1 =~ ^[0-9]+\.[0-9]+\.[0-9]+-[0-9]+$ ]]; then
    echo "Использование: $0 <X.Y.Z-N>" >&2
    exit 1
fi

if ! awk -v heading="## [$1]" '
    /^## / {
        if (found) exit
        found = ($0 == heading || index($0, heading " ") == 1)
        if (found) section = section $0 "\n"
        next
    }
    found {
        if ($0 ~ /^### /) {
            in_group = 1
        } else if (in_group && $0 ~ /^[[:blank:]]*- [[:blank:]]*[^[:space:]]/) {
            has_item = 1
        }
        section = section $0 "\n"
    }
    END {
        if (!has_item) exit 1
        printf "%s", section
    }
' "$(dirname "$0")/../CHANGELOG.md"; then
    echo "В CHANGELOG.md нет секции [$1] с пунктами изменений" >&2
    exit 1
fi
