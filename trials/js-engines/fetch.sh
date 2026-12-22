#!/usr/bin/env bash
# Downloads YouTube's results page and its main desktop bundle into .cache (git-ignored)
# for `run.sh bundle`. Never commit them: they are YouTube's code.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p .cache/ext
ua="Mozilla/5.0 (Windows NT 10.0; Win64; x64)"
get() { curl -sSL --fail --compressed --max-time 60 -A "$ua" -o "$1" "$2"; }
get .cache/page.html "https://www.youtube.com/results?search_query=rust"
# The page only names the first module set (m=base); the app asks for the rest itself.
base=$(grep -oE '/s/_/ytmainappweb/_/js/[^"\\]*/m=base' .cache/page.html | head -1)
[ -n "$base" ] || { echo "no ytmainappweb script in the page" >&2; exit 1; }
url="https://www.youtube.com$(echo "$base" | sed 's#/d=1/#/d=1/exm=base/ed=1/#; s#/m=base$#/m=late,app#')"
get .cache/bundle.js "$url"
echo "$(wc -c < .cache/bundle.js) bytes from $url"
# The page's own external scripts, in document order, for the in-page run.
n=0
while read -r u; do
    u=$(echo "$u" | sed 's/&amp;/\&/g; s#^//#https://#; s#^/#https://www.youtube.com/#')
    get ".cache/ext/$n.js" "$u"
    n=$((n + 1))
done < <(perl -0ne 'print "$1\n" while /<script\b[^>]*?\bsrc="([^"]+)"/g' .cache/page.html)
echo "$n external scripts"
