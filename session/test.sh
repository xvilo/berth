#!/bin/bash
# Runs berth-session against a local git repository, with stand-ins for
# claude and gh. Needs bash, git, jq.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null; rm -rf "$root"' EXIT
failed=0
# Without the Claude Code of whoever runs this.
clean_path=/usr/local/bin:/usr/bin:/bin:$(dirname "$(command -v jq)"):$(dirname "$(command -v git)")

check() {
    local what=$1
    shift
    if "$@" >/dev/null 2>&1; then echo "ok   $what"; else echo "FAIL $what"; failed=1; fi
}

not() { ! "$@"; }

eventually() {
    for _ in $(seq 50); do
        "$@" >/dev/null 2>&1 && return 0
        sleep 0.1
    done
    return 1
}

setup() {
    dir="$root/$1"
    mkdir -p "$dir"/{home,login,run,bin}
    git init -q -b main "$dir/seed"
    git -C "$dir/seed" -c user.name=t -c user.email=t@example.test commit -q --allow-empty -m one
    git -C "$dir/seed" branch dev
    git clone -q --bare "$dir/seed" "$dir/origin.git"
    cat >"$dir/bin/gh" <<'S'
#!/bin/bash
echo "gh $*" >>"$FAKE/calls"
S
    cat >"$dir/bin/curl" <<'S'
#!/bin/bash
echo "curl $*" >>"$FAKE/calls"
[ ! -e "$FAKE/offline" ] || exit 6
cat "$FAKE/install.sh"
S
    cat >"$dir/bin/claude" <<'S'
#!/bin/bash
echo "claude $*" >>"$FAKE/calls"
case "$1" in
    auth) [ -e "$CLAUDE_SECURESTORAGE_CONFIG_DIR/.credentials.json" ] ;;
    remote-control)
        pwd -P >"$FAKE/cwd"
        trap 'sleep 0.3; echo "Environment preserved."; echo "signed off" >>"$FAKE/calls"; exit 0' TERM
        # The way the real one draws its status, once a second.
        up=""
        while [ ! -e "$FAKE/crash" ]; do
            printf '%b·✔︎· %s · harbor\n    Capacity: 1/32\n' "$up" "$(cat "$FAKE/status" 2>/dev/null || echo Connected)"
            printf '\nContinue in the Claude mobile app or https://claude.ai/code?environment=env_1\n'
            printf '    \033]8;;https://claude.ai/code/session_abc123?from=cli\aharbor\033]8;;\a\n'
            up='\033[5A\033[J'
            echo draw >>"$FAKE/draws"
            sleep 0.1
        done
        rm "$FAKE/crash"
        echo "Error: lost the connection"
        exit 1
        ;;
esac
S
    chmod +x "$dir"/bin/*
}

# With launch=exec, a job is berth-session itself, so signals reach it.
run() {
    ${launch:-} env -i PATH="$dir/home/.local/bin:$dir/bin:$here:$clean_path" HOME="$dir/home" FAKE="$dir" GH_TOKEN=t \
        CLAUDE_SECURESTORAGE_CONFIG_DIR="$dir/login" BERTH_RUN_DIR="$dir/run" \
        BERTH_CLONE_URL="$dir/origin.git" BERTH_REPO=octo/harbor BERTH_RETRY_SECONDS=0.2 \
        BERTH_PERMISSION_MODE=default BERTH_GIT_USER_NAME=Ada BERTH_GIT_USER_EMAIL=ada@example.test \
        "$@"
}

session() { run "$here/berth-session" "$@"; }
login() {
    echo '{"claudeAiOauth":{"accessToken":"s3cret","accountUuid":"acc-1","organizationUuid":"org-1"}}' \
        >"$dir/login/.credentials.json"
}
account() { jq -c .oauthAccount "$dir/home/.claude.json"; }
state_is() { [ "$(session status | jq -r .state)" = "$1" ]; }
unsaved() { session status | jq -r '.unsaved | join("; ")'; }
unsaved_has() { unsaved | grep -q "$1"; }
clean() { [ "$(session status | jq '.unsaved | length')" = 0 ]; }

setup first
repo="$dir/home/src/harbor"
check "status before start says starting" state_is starting
check "there is nothing to lose before there is a checkout" clean
launch="exec" session run >"$dir/log" 2>&1 &
check "waits for a login" eventually state_is waiting_for_login
check "is not ready without a login" not session ready
check "says how to log in" grep -q "claude auth login" "$dir/log"
login
check "connects once there is a login" eventually state_is connected
check "is ready when connected" session ready
check "reports the link to the environment, not to its first session" test "$(session status | jq -r .link)" = "https://claude.ai/code?environment=env_1"
check "clones the repository" test -d "$repo/.git"
check "runs in the checkout" test "$(cd "$repo" && pwd -P)" = "$(cat "$dir/cwd")"
check "uses gh for git" grep -q "gh auth setup-git" "$dir/calls"
check "sets the git identity" test "$(HOME="$dir/home" git config --global user.name)" = Ada
check "passes name, worktrees and permission mode" \
    grep -q -- "remote-control --name harbor --spawn worktree --permission-mode default" "$dir/calls"
check "trust and consent are answered" jq -e --arg d "$repo" \
    '.hasCompletedOnboarding and .remoteDialogSeen and .projects[$d].hasTrustDialogAccepted' "$dir/home/.claude.json"

check "takes the account over from the shared login" \
    test "$(account)" = '{"accountUuid":"acc-1","organizationUuid":"org-1"}'
check "keeps tokens out of .claude.json" not grep -q s3cret "$dir/home/.claude.json"

drawn() { [ "$(wc -l <"$dir/draws")" -ge "$1" ]; }
logged() { [ "$(grep -c -- "$1" "$dir/log")" = "$2" ]; }
draw_more() { eventually drawn $(($(wc -l <"$dir/draws") + 5)); }
draw_more
check "logs a status that stays the same once" logged "Connected · harbor" 1
check "logs a repeated link once" logged "environment=env_1" 1
check "logs no terminal codes" not grep -q $'[\033\a]' "$dir/log"
check "logs what a terminal link says" grep -q "^    harbor$" "$dir/log"
echo Reconnecting >"$dir/status"
check "logs a new status" eventually logged "Reconnecting · harbor" 1
echo Connected >"$dir/status"
check "logs a status that comes back" eventually logged "Connected · harbor" 2
draw_more
check "logs only the line that changed" logged "Capacity: 1/32" 1

check "a fresh clone has nothing unsaved" clean
touch "$repo/new"
check "sees uncommitted files" unsaved_has "uncommitted"
git -C "$repo" add new && git -C "$repo" -c user.name=t -c user.email=t@example.test commit -q -m two
check "sees unpushed commits" unsaved_has "unpushed"
git -C "$repo" push -q origin main
check "is clean after a push" clean
git -C "$repo" worktree add -q -b wt "$repo/.claude/worktrees/wt"
check "a worktree by itself is not unsaved work" clean
touch "$repo/.claude/worktrees/wt/file"
check "sees changes in a worktree" unsaved_has "uncommitted"
rm "$repo/.claude/worktrees/wt/file"
git -C "$repo/.claude/worktrees/wt" checkout -q --detach
git -C "$repo/.claude/worktrees/wt" -c user.name=t -c user.email=t@example.test commit -q --allow-empty -m three
check "sees commits on a detached worktree" unsaved_has "unpushed"
git -C "$repo" worktree remove --force "$repo/.claude/worktrees/wt"
echo x >"$repo/new" && git -C "$repo" -c user.name=t -c user.email=t@example.test stash -q
check "sees a stash" unsaved_has "stash"

touch "$dir/crash"
check "restarts remote control when it exits" eventually bash -c "[ \$(grep -c remote-control '$dir/calls') -ge 2 ]"
check "logs why it stopped" grep -q "Error: lost the connection" "$dir/log"
check "connects again" eventually state_is connected
kill %1 2>/dev/null
check "stops when asked to" eventually bash -c "! kill -0 $! 2>/dev/null"
check "lets Remote Control sign off before it stops" grep -q "signed off" "$dir/calls"
check "logs that it signed off" grep -q "Environment preserved" "$dir/log"

echo '{"kept":1,"oauthAccount":{"accountUuid":"acc-1","organizationUuid":"org-1","displayName":"S"}}' >"$dir/home/.claude.json"
echo changed >"$repo/local"
launch="exec" session run >"$dir/log2" 2>&1 &
check "starts again on an existing checkout" eventually grep -q "claude.ai/code" "$dir/log2"
check "keeps local changes" test "$(cat "$repo/local")" = changed
check "keeps the rest of .claude.json" jq -e '.kept == 1 and .remoteDialogSeen' "$dir/home/.claude.json"
check "keeps the details of the same account" test "$(account | jq -r .displayName)" = S
kill %2 2>/dev/null

setup branch
login
launch="exec" run BERTH_BRANCH=dev "$here/berth-session" run >"$dir/log" 2>&1 &
check "connects on a branch" eventually state_is connected
check "checks out the branch" test "$(git -C "$dir/home/src/harbor" branch --show-current)" = dev
check "names the session after the branch" grep -q -- "--name harbor (dev) --spawn" "$dir/calls"
kill %3 2>/dev/null

setup waiting
launch="exec" session run >"$dir/log" 2>&1 &
waiting=$!
check "waits for a login again" eventually state_is waiting_for_login
kill $waiting
check "stops while it waits for a login" eventually bash -c "! kill -0 $waiting 2>/dev/null"

setup newbranch
login
launch="exec" run BERTH_BRANCH=feat/new "$here/berth-session" run >"$dir/log" 2>&1 &
check "connects on a branch that doesn't exist yet" eventually state_is connected
check "makes the branch" test "$(git -C "$dir/home/src/harbor" branch --show-current)" = feat/new
kill $! 2>/dev/null

setup app
login
echo ghs_first >"$dir/token"
in_app() { run GH_TOKEN= GIT_TERMINAL_PROMPT=0 BERTH_GITHUB_TOKEN_FILE="$dir/token" BERTH_GH="$dir/bin/gh" "$@"; }
git_login() { printf 'protocol=https\nhost=%s\n\n' "$1" | in_app git credential fill; }
git_uses() { git_login github.com | grep -qx "password=$1"; }
cat >"$dir/bin/gh" <<'S'
#!/bin/bash
echo "gh $*" >>"$FAKE/calls"
echo "token ${GH_TOKEN:-none}"
S
launch="exec" in_app "$here/berth-session" run >"$dir/log" 2>&1 &
app=$!
check "connects with a token file" eventually state_is connected
check "git logs in with the token file" git_uses ghs_first
check "git logs in as GitHub wants for an App" grep -qx "username=x-access-token" <(git_login github.com)
check "git offers the token to no other host" not grep -q ghs_ <(git_login example.test)
check "gh gets the token from the file" test "$(in_app "$here/gh" pr list)" = "token ghs_first"
check "gh gets its arguments" grep -qx "gh pr list" "$dir/calls"
echo ghs_second >"$dir/token"
check "git picks up a new token" git_uses ghs_second
check "gh picks up a new token" test "$(in_app "$here/gh" pr list)" = "token ghs_second"
check "the token is not kept in git's config or the log" not grep -rq ghs_ "$dir/home/.gitconfig" "$dir/log"
rm "$dir/token"
check "gh fails without the token file" not in_app "$here/gh" pr list
check "gh keeps a fixed token" test "$(run BERTH_GH="$dir/bin/gh" "$here/gh" pr list)" = "token t"
kill $app 2>/dev/null

setup unreachable
rm -rf "$dir/origin.git"
session run >"$dir/log" 2>&1
check "a failed clone ends the pod with an error" test $? -ne 0
check "and leaves no half checkout" test ! -e "$dir/home/src/harbor"

# Like the real installer: it leaves a version that is already there alone, even
# one that can't run here.
installs_claude() {
    mv "$dir/bin/claude" "$dir/claude"
    cat >"$dir/install.sh" <<'S'
versions="$HOME/.local/share/claude/versions"
mkdir -p "$versions" "$HOME/.local/bin"
[ -e "$versions/1" ] || cp "$FAKE/claude" "$versions/1"
ln -sf "$versions/1" "$HOME/.local/bin/claude"
S
}
foreign_claude() {
    mkdir -p "$dir/home/.local/share/claude/versions" "$dir/home/.local/bin"
    printf '\177ELF\2\1\1\0not for this machine' >"$dir/home/.local/share/claude/versions/1"
    chmod +x "$dir/home/.local/share/claude/versions/1"
    ln -sf "$dir/home/.local/share/claude/versions/1" "$dir/home/.local/bin/claude"
}
stop() {
    kill $!
    wait $!
} 2>/dev/null
fails() {
    session run >"$dir/log-failed" 2>&1 &
    local pid=$!
    eventually bash -c "! kill -0 $pid" || { kill $pid; return 1; }
    ! wait $pid
}
installs() { grep -c install.sh "$dir/calls"; }

setup moved
login
installs_claude
launch="exec" session run >"$dir/log" 2>&1 &
check "installs Claude Code when there is none" eventually state_is connected
stop
launch="exec" session run >"$dir/log2" 2>&1 &
check "starts again with the same Claude Code" eventually grep -q "claude.ai/code" "$dir/log2"
check "installs it only once" test "$(installs)" = 1
stop

repo="$dir/home/src/harbor"
echo changed >"$repo/local"
mkdir -p "$dir/home/.claude/projects" && echo said >"$dir/home/.claude/projects/transcript"
foreign_claude
touch "$dir/offline"
check "ends with an error when a Claude Code that can't run can't be replaced" fails
rm "$dir/offline"
launch="exec" session run >"$dir/log3" 2>&1 &
check "replaces it on the next start" eventually grep -q "claude.ai/code" "$dir/log3"
check "keeps the checkout" test "$(cat "$repo/local")" = changed
check "keeps the transcripts" test "$(cat "$dir/home/.claude/projects/transcript")" = said
stop

foreign_claude
echo 'exit 0' >"$dir/install.sh"
check "ends with an error when the installer leaves nothing that runs" fails

setup broken
mkdir -p "$dir/home/src/harbor"
check "status fails when git can't tell what is unsaved" not session status

exit $failed
