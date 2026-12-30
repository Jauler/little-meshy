#!/bin/sh
# Runs ./dev on another computer, with the files of this checkout. Use ./dev on.
#
# Everything there is in one folder and one build cache per checkout, so several can work at
# the same time. The other computer needs Docker, rsync, Python and pytest.
set -eu
host=$1; shift
name=$(basename "$PWD")
folder=/var/lib/meshy-dev/$name
list=$(mktemp); trap 'rm -f "$list"' EXIT

case ${1:-} in
    check | test | cov | lint | e2e | android | run | run-android) ;;
    *) echo "only tests and builds of the app can run on another computer" >&2; exit 2 ;;
esac

# Only what git would take, so nothing private such as signing/ leaves this computer.
# Without files that are deleted but not committed yet.
{
    git ls-files -co --exclude-standard
    git -C libtelio ls-files -co --exclude-standard | sed 's|^|libtelio/|'
} | grep -v '^\.claude/' | sort -u | while IFS= read -r file; do
    if [ -f "$file" ] || [ -L "$file" ]; then echo "$file"; fi
done > "$list"

# Compared by content. Changed files get the current time there, or cargo could miss them.
ssh "$host" "mkdir -p $folder"
rsync -rlpc --files-from="$list" ./ "$host:$folder/"
# Tests would still find files that are gone here
ssh "$host" "cd $folder && cat > .files.new && touch .files &&
    LC_ALL=C sort -o .files .files && LC_ALL=C sort -o .files.new .files.new &&
    LC_ALL=C comm -23 .files .files.new | xargs -r -d '\n' rm -f -- && mv .files.new .files" < "$list"

# Complete E2E runs that passed are remembered for all checkouts, by the content of the files
# without the docs. One with the phone includes one without. --again runs it anyway.
again=
for word in "$@"; do
    shift
    if [ "$word" = --again ]; then again=1; else set -- "$@" "$word"; fi
done
case "$*" in
    e2e) run=linux ;;
    "e2e --android") run=android ;;
    *) run= ;;
esac
known="grep -m1 -E \"^\$before ($run|android) \" ../passed 2>/dev/null"
[ -z "$again" ] || known=false
content="grep -Ev '(\.md|^ideas\.txt|^bugs\.txt)$' .files | tr '\\n' '\\0' | xargs -0 sha256sum | sha256sum | cut -c1-64"

quoted=
for word in "$@"; do quoted="$quoted '$(printf %s "$word" | sed "s/'/'\\\\''/g")'"; done
# The E2E tests install the app that is there, which would be the one of an earlier run
first=
case " $* " in " e2e"*" --android "*) first="./dev android &&" ;; esac
tty=; [ -t 0 ] && [ -t 1 ] && tty=-t
status=0
# One command at a time per checkout, as the next one changes its files
ssh $tty "$host" "cd $folder && exec 9>.lock && flock 9 || exit
    export MESHY_CACHE=meshy-build-$name ANDROID_HOME=/var/lib/meshy-dev/sdk
    if [ -n '$run' ]; then
        before=\$($content)
        if $known; then exit 77; fi
    fi
    $first ./dev $quoted || exit
    # Another command may have sent changed files in the meantime
    if [ -n '$run' ] && [ \"\$before\" = \"\$($content)\" ]; then
        echo \"\$before $run \$(date '+%F %T') $name\" >> ../passed
    fi" || status=$?
if [ -n "$run" ] && [ $status = 77 ]; then
    echo "this code has passed already, see the line above. --again runs it anyway"
    exit 0
fi

if [ "$1" = e2e ]; then
    logs=tests/e2e/logs/${host#*@}
    mkdir -p "$logs"
    rsync -r --delete "$host:$folder/tests/e2e/logs/" "$logs/"
    echo "the logs are in $logs"
fi
exit $status
