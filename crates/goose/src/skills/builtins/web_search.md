---
name: web-search
description: Search the web and extract page content using DuckDuckGo (no API key required), Tavily, or SearXNG. Use whenever the task needs current information, facts not in training data, or content from a specific URL.
---

## Requirements

- Install [`uv`](https://docs.astral.sh/uv/getting-started/installation/) for your operating system.
- No API key required for the default DuckDuckGo path

## Search

**DuckDuckGo in a POSIX shell (no API key):**
```bash
uvx ddgs text -q "your query here" -m 5
```

In the default Windows shell (`cmd.exe`), use UTF-8 so `ddgs` can print results with non-ASCII characters.

```cmd
set "PYTHONIOENCODING=utf-8" && uvx ddgs text -q "your query here" -m 5
```

**Tavily (richer results, requires `TAVILY_API_KEY`):**
```bash
uvx --from tavily-python python -c "
import os
from tavily import TavilyClient
r = TavilyClient(os.environ['TAVILY_API_KEY']).search('your query here', max_results=5)
for res in r['results']:
    print(res['url'])
    print(res['content'])
    print()
"
```

**SearXNG (self-hosted, requires `SEARXNG_URL`):**
```bash
curl -sG --data-urlencode "q=your query here" --data "format=json" "${SEARXNG_URL}/search" | python3 -c "
import json, sys
data = json.load(sys.stdin)
for r in data.get('results', [])[:5]:
    print(r['url'])
    print(r.get('content',''))
    print()
"
```

In a POSIX shell, prefer Tavily when `TAVILY_API_KEY` is set, then SearXNG when `SEARXNG_URL` is set, then DuckDuckGo.

## Extract page content

### Windows (`cmd.exe`)

Run each command on one line in its own shell call. First create a temporary directory.

```cmd
set "PYTHONIOENCODING=utf-8" && uv run --no-project python -c "from tempfile import mkdtemp; print(mkdtemp(prefix='goose-page-'))"
```

Replace `TEMP_DIR` with the printed path and substitute the page URL. Continue only when the download succeeds.

```cmd
curl.exe -fsSL --max-time 15 -A "Mozilla/5.0" --output "TEMP_DIR\page.html" "https://example.com/"
```

Convert the downloaded HTML to UTF-8 text.

```cmd
uv run --no-project --with html2text python -X utf8 -m html2text --ignore-links --decode-errors replace "TEMP_DIR\page.html" > "TEMP_DIR\page.txt"
```

Read the text or preview the beginning and end of a long page.

```cmd
uv run --no-project python -X utf8 -c "from pathlib import Path; import sys; text = Path(sys.argv[1]).read_text(encoding='utf-8'); print(text if len(text) <= 15000 else text[:7500] + '\n\n[...]\n\n' + text[-7500:])" "TEMP_DIR\page.txt"
```

If the preview is truncated, include the path to `TEMP_DIR\page.txt` so the user can read the full text.

### POSIX shells

```bash
url="https://example.com"
tmpfile=$(mktemp /tmp/page-XXXXXX)
curl -sL --max-time 15 -A "Mozilla/5.0" "$url" | uvx html2text --ignore-links > "$tmpfile" 2>/dev/null
wc -c "$tmpfile"
head -c 15000 "$tmpfile"
```

If the page is larger than 15 000 characters, show both head and tail so the user can decide whether to read the full file:
```bash
echo "--- HEAD ---"
head -c 7500 "$tmpfile"
echo ""
echo "--- TAIL ---"
tail -c 7500 "$tmpfile"
echo ""
echo "(Full content saved to $tmpfile)"
```

## Rules

- Always quote search queries to avoid shell word-splitting.
- Respect robots.txt for scraping; do not hammer a host with repeated requests.
- Never send authentication cookies or session tokens to external URLs.
- If a page returns a login wall or CAPTCHA, report the URL and stop; do not attempt to bypass it.
