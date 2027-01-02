#!/bin/bash
# Runs berth-session against a local git repository, with stand-ins for
# claude, gh and docker. Needs bash, git, jq, socat, script.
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
    doctor) cat "$FAKE/doctor" 2>/dev/null ;;
    plugin) [ "$3" != bad ] || { echo Installing; echo "✘ no such plugin"; exit 1; } ;;
    /login) pwd -P >"$FAKE/login-cwd" ;;
    remote-control)
        pwd -P >"$FAKE/cwd"
        while [ $# -gt 0 ] && [ "$1" != --debug-file ]; do shift; done
        echo "2026-12-27T10:20:10.758Z [DEBUG] [bridge:api] something else" >>"$2"
        (: >"$2-session_1") 2>/dev/null && touch "$FAKE/session-log"
        trap 'sleep 0.3; echo "Environment preserved."; echo "signed off" >>"$FAKE/calls"; exit 0' TERM
        [ ! -e "$FAKE/stubborn" ] || trap '' TERM
        [ ! -e "$FAKE/refusal" ] || cat "$FAKE/refusal" >>"$2"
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
    --continue | --remote-control)
        echo "a screen" $'\033[1mthat asks\033[0m'
        [ ! -e "$FAKE/broken" ] || { cat "$FAKE/broken"; exit 1; }
        [ -t 0 ] && [ -t 1 ] || exit 2
        if [ "$1" = --continue ] && [ ! -e "$FAKE/conversation" ]; then
            # With codes around it, as the real one, and as it leaves the terminal.
            printf '\0337\033[r\0338\033[38;5;211m%s\033[39m\r\n\033[?25h\033(B\017\033[0m\0337\0338' \
                "$(cat "$FAKE/nothing" 2>/dev/null || echo No conversation found to continue)"
            exit 1
        fi
        while [ "$1" != --debug-file ]; do shift; done
        said() { echo "2026-12-27T10:20:10.758Z [DEBUG] $1" >>/dev/fd/3; }
        trap 'sleep 0.3; echo "signed off" >>"$FAKE/calls"; exit 0' TERM
        said "a message with [bridge:repl] handleStateChange state=failed in it"
        if [ -e "$FAKE/refusal" ]; then
            cat "$FAKE/refusal" >>/dev/fd/3
        else
            touch "$FAKE/conversation"
            mkdir -p "$HOME/.claude/projects/harbor" && touch "$HOME/.claude/projects/harbor/1.jsonl"
            said "[remote-bridge] Created session cse_abc123"
            said "[bridge:repl] handleStateChange state=ready detail=\"undefined\""
            said "[bridge:repl] handleStateChange state=connected detail=\"undefined\""
        fi
        while [ ! -e "$FAKE/crash" ]; do
            [ ! -e "$FAKE/more" ] || { cat "$FAKE/more" >>/dev/fd/3; rm "$FAKE/more"; }
            sleep 0.1
        done
        rm "$FAKE/crash"
        ;;
esac
S
    chmod +x "$dir"/bin/*
}

# With launch=exec, a job is berth-session itself, so signals reach it.
run() {
    ${launch:-} env -i PATH="$dir/home/.local/bin:$dir/bin:$here:$clean_path" HOME="$dir/home" FAKE="$dir" GH_TOKEN=t \
        CLAUDE_SECURESTORAGE_CONFIG_DIR="$dir/login" BERTH_RUN_DIR="$dir/run" \
        BERTH_CLONE_URL="$dir/origin.git" BERTH_REPO=octo/harbor BERTH_RETRY_SECONDS=0.2 BERTH_REFUSED_RETRY_SECONDS="${refused_retry:-300}" \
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
mkdir -m 000 "$repo/data"
check "sees a directory that git can't read" unsaved_has "1 directories that git can't read in harbor"
echo /data >>"$repo/.git/info/exclude"
check "but not one that git ignores" clean
rmdir "$repo/data"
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

check "leaves no debug logs of sessions" not test -e "$dir/session-log"
check "nor copies of what is said in them" test -f "$dir/home/.claude/child-logs"
check "has no message when all is well" test "$(session status | jq .message)" = null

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

setup elsewhere
login
host=git.example.test:8443
elsewhere() {
    run GH_TOKEN= GIT_TERMINAL_PROMPT=0 BERTH_CLONE_URL= BERTH_REPO=group/sub/harbor \
        BERTH_GIT_HOST=$host BERTH_GH="$dir/bin/gh" "$@"
}
on_gitlab() { elsewhere BERTH_GIT_TOKEN_VAR=GITLAB_TOKEN GITLAB_TOKEN=glpat_one "$@"; }
elsewhere_login() { "$1" git credential fill <<<"protocol=https"$'\n'"host=$2"$'\n'; }
# Only the right address leads to the repository.
run git config --global "url.$dir/origin.git.insteadOf" "https://$host/group/sub/harbor.git"
launch="exec" on_gitlab "$here/berth-session" run >"$dir/log" 2>&1 &
elsewhere=$!
check "connects with a repository on another host" eventually state_is connected
check "git logs in there" grep -qx "password=glpat_one" <(elsewhere_login on_gitlab $host)
check "github.com doesn't get that token" not grep -q glpat <(elsewhere_login on_gitlab github.com)
check "nor does the same host on another port" not grep -q glpat <(elsewhere_login on_gitlab git.example.test)
check "the token isn't kept in git's config" not grep -q glpat "$dir/home/.gitconfig"
check "gh has no part in it" not grep -q "^gh " "$dir/calls"
glab_config="$dir/home/.config/glab-cli/config.yml"
check "glab knows that host and no other" test "$(cat "$glab_config")" = "hosts:
    $host:
        api_protocol: https
        git_protocol: https"
check "only the session can read what glab keeps" test "$(stat -c %a "$glab_config")" = 600
check "the token isn't in there" not grep -q glpat "$glab_config"
kill $elsewhere
check "stops there too" eventually bash -c "! kill -0 $elsewhere 2>/dev/null"
echo mine >"$glab_config"
launch="exec" on_gitlab "$here/berth-session" run >"$dir/log2" 2>&1 &
elsewhere=$!
check "starts there again" eventually grep -q "claude.ai/code" "$dir/log2"
check "keeps glab's config of last time" test "$(cat "$glab_config")" = mine
kill $elsewhere

setup enterprise
login
host=git.example.test
echo ghs_company >"$dir/token"
on_enterprise() { elsewhere BERTH_GIT_TOKEN_VAR=GH_ENTERPRISE_TOKEN BERTH_GITHUB_TOKEN_FILE="$dir/token" "$@"; }
cat >"$dir/bin/gh" <<'S'
#!/bin/bash
echo "${GH_TOKEN:-none} ${GH_ENTERPRISE_TOKEN:-none}"
S
run git config --global "url.$dir/origin.git.insteadOf" "https://$host/group/sub/harbor.git"
launch="exec" on_enterprise "$here/berth-session" run >"$dir/log" 2>&1 &
enterprise=$!
check "connects with GitHub Enterprise" eventually state_is connected
check "git logs in there with an App too" grep -qx "password=ghs_company" <(elsewhere_login on_enterprise $host)
check "gh gets the token for that host only" test "$(on_enterprise "$here/gh")" = "none ghs_company"
check "glab has no part in it" test ! -e "$dir/home/.config/glab-cli"
kill $enterprise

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

setup skills
login
skills="$dir/home/.claude/skills"
# Repositories with skills, as lines of "repository directory".
while read -r name at; do
    [ -d "$dir/$name" ] || git init -q -b main "$dir/$name"
    mkdir -p "$dir/$name/$at"
    echo "$name $at" >"$dir/$name/$at/SKILL.md"
done <<'S'
many skills/one
many skills/group/two
many skills/one/examples/inner
many template
many extra/three
single .
S
commit() { git -C "$1" add -A && git -C "$1" -c user.name=t -c user.email=t@example.test commit -q -m x; }
commit "$dir/many" && commit "$dir/single"
git -C "$dir/many" tag v1
repo_with() { jq -nc --arg url "$1" --argjson more "$2" '{url: $url, ref: null, path: null, skills: [], tokenFile: null} + $more'; }
with_skills() {
    local all=$1
    shift
    rm -f "$dir/run/state"
    launch="exec" run BERTH_SKILLS="$all" "$@" "$here/berth-session" run >"$dir/log" 2>&1 &
    session=$!
    eventually state_is connected
}
no_more() { kill $session; wait $session 2>/dev/null; }
linked() { (cd "$skills" && echo *); }
text() { [ "$(cat "$skills/$1/SKILL.md")" = "$2" ]; }

mkdir -p "$skills/mine"
echo mine >"$skills/mine/SKILL.md"
all=$(jq -nc --argjson many "$(repo_with "$dir/many" '{}')" --argjson single "$(repo_with "$dir/single" '{}')" \
    '{text: ["cost", "mine"], repos: [$many, $single],
        plugins: [{marketplace: "anthropics/skills", install: ["document-skills@anthropic-agent-skills", "bad"]}]}')
with_skills "$all" BERTH_SKILL_TEXT_0=$'---\nname: cost\n---\nIt is $5' BERTH_SKILL_TEXT_1=other
check "a session with skills connects" state_is connected
check "they are all there, without what is inside another" test "$(linked)" = "cost mine one single two"
check "text is kept as it is" text cost $'---\nname: cost\n---\nIt is $5'
check "a repository can be a skill by itself" text single "single ."
check "a skill that was there is left alone" text mine mine
check "and the log says so" grep -q "already is a skill mine" "$dir/log"
check "plugins come from their marketplace" grep -qx \
    "claude plugin install document-skills --marketplace anthropics/skills" "$dir/calls"
check "one that fails doesn't stop the session" grep -q "could not add the plugin bad .*✘ no such plugin" "$dir/log"
no_more

rm "$dir/many/skills/one/SKILL.md"
echo new >"$dir/many/skills/group/two/SKILL.md"
commit "$dir/many"
with_skills "$all" BERTH_SKILL_TEXT_0=a BERTH_SKILL_TEXT_1=b
check "a restart gets what is new, and drops what is gone" test "$(linked)" = "cost inner mine single two"
check "with the new text" text two new
no_more
mv "$dir/many" "$dir/gone"
with_skills "$all" BERTH_SKILL_TEXT_0=a BERTH_SKILL_TEXT_1=b
check "a repository that can't be reached leaves the last ones" text two new
check "and the log says that too" grep -q "using those of last time" "$dir/log"
no_more
mv "$dir/gone" "$dir/many"

only() { jq -nc --argjson repo "$(repo_with "$dir/many" "$1")" '{text: [], repos: [$repo], plugins: []}'; }
with_skills "$(only '{"ref": "v1", "skills": ["one", "nope"]}')"
check "a tag and a choice of skills" test "$(linked)" = "mine one"
check "a skill that isn't there is in the log" grep -q "no skill nope" "$dir/log"
no_more
with_skills "$(only "{\"ref\": \"$(git -C "$dir/many" rev-parse v1)\", \"path\": \"extra/\"}")"
check "a commit and a directory" test "$(linked)" = "mine three"
no_more

# Asks for a login, and keeps what it gets.
cat >"$dir/private" <<'S'
#!/bin/bash
while IFS= read -r line && [ "${#line}" -gt 1 ]; do
    case "$line" in [Aa]uthorization:*) echo "$line" >>"$FAKE/logins" ;; esac
done
printf 'HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm="x"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n'
S
chmod +x "$dir/private"
port=$((25000 + $$ % 5000))
FAKE="$dir" socat "TCP-LISTEN:$port,bind=127.0.0.1,reuseaddr,fork" EXEC:"$dir/private" 2>/dev/null &
service=$!
echo s3cret >"$dir/token"
private() { repo_with "http://127.0.0.1:$port/a/private.git" "{\"tokenFile\": \"$1\"}"; }
with_skills "$(jq -nc --argjson a "$(private "$dir/token")" --argjson b "$(private "$dir/none")" \
    '{text: ["cost"], repos: [$a, $b], plugins: []}')" BERTH_SKILL_TEXT_0=a
check "a private repository gets its own token" grep -q "Basic $(printf 'x-access-token:s3cret' | base64)" "$dir/logins"
check "a missing token is in the log" grep -q "token for .* isn't there" "$dir/log"
check "a token isn't" not grep -rq s3cret "$dir/log" "$dir/home"
check "and the session has its other skills" test "$(linked)" = "cost mine"
no_more
kill $service

setup settings
login
settings="$dir/home/.claude/settings.json"
with_settings() {
    rm -f "$dir/run/state"
    launch="exec" run BERTH_CLAUDE_SETTINGS="$1" "$here/berth-session" run >"$dir/log" 2>&1 &
    session=$!
    eventually state_is connected
}
settings_are() { [ "$(jq -cS . "$settings")" = "$1" ]; }
with_settings '{"attribution":{"commit":"","pr":""},"permissions":{"allow":["A"]}}'
check "a session gets the Claude settings" settings_are '{"attribution":{"commit":"","pr":""},"permissions":{"allow":["A"]}}'
check "and says nothing when they are fine" not grep -q "accept a setting" "$dir/log"
no_more
echo '{"attribution":{"commit":"x","sessionUrl":true},"enabledPlugins":{"p@m":true},"permissions":{"allow":["B"]}}' >"$settings"
printf 'Fine\n- no\n\nInvalid settings\n- model: Expected string\n- model: Expected string\n\nOther\n- no\n' >"$dir/doctor"
with_settings '{"attribution":{"commit":""},"permissions":{"allow":["A"]}}'
check "a restart keeps what else is in the file" settings_are \
    '{"attribution":{"commit":"","sessionUrl":true},"enabledPlugins":{"p@m":true},"permissions":{"allow":["B","A"]}}'
check "what Claude Code doesn't accept is in the log, once" test "$(grep "accept a setting" "$dir/log")" = \
    "berth: Claude Code doesn't accept a setting: model: Expected string"
no_more
echo '{broken' >"$settings"
with_settings '{"model":"opus"}'
check "a file that can't be read is left alone" test "$(cat "$settings")" = '{broken'
check "and the log says that" grep -q "leaving out session.claudeSettings" "$dir/log"
no_more

# Containers are lines "port protocol" in $FAKE/containers, and $FAKE/events is
# where Docker says that something changed.
fakes_docker() {
    mkfifo "$dir/events"
    : >"$dir/containers"
    cat >"$dir/bin/docker" <<'S'
#!/bin/bash
[ ! -e "$FAKE/down" ] || exit 1
if [ -e "$FAKE/hiccup-$1" ]; then rm "$FAKE/hiccup-$1"; exit 1; fi
case "$1" in
    ps) [ ! -s "$FAKE/containers" ] || echo id ;;
    inspect)
        jq -Rn '[inputs | split(" ") | {NetworkSettings: {Ports: {"80/\(.[1])": [
            {HostIp: "0.0.0.0", HostPort: .[0]}, {HostIp: "::", HostPort: .[0]}], "81/tcp": null}}}]' <"$FAKE/containers"
        ;;
    events) echo events >>"$FAKE/calls"; exec cat <>"$FAKE/events" ;;
esac
S
    chmod +x "$dir/bin/docker"
}
containers() {
    printf '%s' "$1" >"$dir/containers"
    echo . >"$dir/events"
}
docker_dir() { run BERTH_DOCKER_DIR="$dir/d" "$@"; }
# Not the range that outgoing connections use.
port=$((20000 + $$ % 5000))
listens() { bash -c "</dev/tcp/127.0.0.1/$1"; }
listens6() { bash -c "</dev/tcp/::1/$1"; }
says() { [ "$(socat -t2 - "$1" </dev/null)" = "$2" ]; }
ended() { ! kill -0 "$1"; }

setup engine
fakes_docker
mkdir "$dir/d"
socat "TCP-LISTEN:$port,bind=127.0.0.1,reuseaddr,fork" SYSTEM:"echo hello" 2>/dev/null &
service=$!
launch="exec" docker_dir "$here/berth-ports" engine >"$dir/log" 2>&1 &
ports=$!
check "the engine listens for events" eventually grep -q events "$dir/calls"
containers "$port tcp
$((port + 1)) udp
"
check "a published port gets a socket" eventually says "UNIX-CONNECT:$dir/d/port-$port.sock" hello
check "one of UDP doesn't" test ! -e "$dir/d/port-$((port + 1)).sock"
containers ""
check "the socket goes with the container" eventually test ! -e "$dir/d/port-$port.sock"
containers "$port tcp"
check "and comes back with the next one" eventually says "UNIX-CONNECT:$dir/d/port-$port.sock" hello
kill $ports
check "the engine's ports stop when asked to" eventually ended $ports
check "and leave no socket" test ! -e "$dir/d/port-$port.sock"
socat "UNIX-LISTEN:$dir/d/port-$((port + 1)).sock,fork" SYSTEM:"echo hello" 2>/dev/null &
other_service=$!
echo "$((port + 1)) tcp" >"$dir/containers"
launch="exec" docker_dir BERTH_RETRY_SECONDS=60 "$here/berth-ports" session >"$dir/log" 2>&1 &
ports=$!
has_ipv6() { [ -e /proc/net/if_inet6 ] && grep -q ' lo$' /proc/net/if_inet6; }
if has_ipv6; then check "all of localhost answers without waiting for a retry" eventually says "TCP6:[::1]:$((port + 1))" hello; fi
kill $ports $service $other_service

setup ports
fakes_docker
mkdir "$dir/d"
port=$((port + 2))
socket="$dir/d/port-$port.sock"
echo "$port tcp" >"$dir/containers"
login
launch="exec" docker_dir "$here/berth-session" run >"$dir/log" 2>&1 &
session=$!
check "a session with Docker connects" eventually state_is connected
check "a port isn't there before its socket" not listens $port
socat "UNIX-LISTEN:$socket,fork" SYSTEM:"echo hello" 2>/dev/null &
service=$!
check "a port answers on localhost" eventually says "TCP:127.0.0.1:$port" hello
if has_ipv6; then check "and on its IPv6 address" eventually says "TCP6:[::1]:$port" hello; fi
for question in ps inspect; do
    touch "$dir/hiccup-$question"
    echo . >"$dir/events"
    check "Docker not answering $question once doesn't close it for good" eventually test ! -e "$dir/hiccup-$question"
    check "it is there again without another event" eventually says "TCP:127.0.0.1:$port" hello
done

slow=$((port + 1))
socat -t5 "UNIX-LISTEN:$dir/d/port-$slow.sock,fork" SYSTEM:"cat >/dev/null; sleep 1; echo late" &
slow_service=$!
socat "TCP-LISTEN:$((port + 2)),bind=127.0.0.1,reuseaddr,fork" SYSTEM:"echo mine" 2>/dev/null &
mine=$!
socat "UNIX-LISTEN:$dir/d/port-$((port + 2)).sock,fork" SYSTEM:"echo container" 2>/dev/null &
other_service=$!
eventually says "TCP:127.0.0.1:$((port + 2))" mine
containers "$port tcp
$slow tcp
$((port + 2)) tcp
"
eventually listens $slow
check "an answer may come long after the question" test "$(echo question | socat -t5 - TCP:127.0.0.1:$slow)" = late
check "a port that is in use is left alone" says "TCP:127.0.0.1:$((port + 2))" mine
told_once() { [ "$(grep -c "forward port $((port + 2))" "$dir/log")" = 1 ]; }
check "and the log says so, once" eventually told_once
taken6() { for _ in $(seq 30); do ! listens6 "$1" || return 0; sleep 0.1; done; return 1; }
check "nor is half of it taken" not taken6 $((port + 2))
kill $mine
check "it is forwarded once it is free" eventually says "TCP:127.0.0.1:$((port + 2))" container
kill $slow_service $other_service
touch "$dir/down"
pkill -P "$(pgrep -P $session -f berth-ports)" cat
check "no port answers when Docker is gone" eventually not listens $port
rm "$dir/down"
check "it answers again when Docker is back" eventually says "TCP:127.0.0.1:$port" hello
containers ""
check "nor when the container is gone" eventually not listens $port
containers "$port tcp"
eventually listens $port
kill $session
check "a session with Docker stops when asked to" eventually ended $session
check "and lets Remote Control sign off" grep -q "signed off" "$dir/calls"
check "and its ports stop too" eventually not listens $port
kill $service

setup refused
login
echo "2026-12-27T10:20:10.759Z [DEBUG] [bridge] Session creation failed with status 403: elevated session requires a trusted device" >"$dir/refusal"
launch="exec" session run >"$dir/log" 2>&1 &
session=$!
message() { session status | jq -r .message; }
starts() { [ "$(grep -c remote-control "$dir/calls")" = "$1" ]; }
check "a session that claude.ai refuses has failed" eventually state_is failed
check "and is not ready" not session ready
check "it says what claude.ai said" grep -q "elevated session requires a trusted device" <(message)
check "and what to do" grep -q "remoteControl: single.*exec -it .* -- berth-session login" <(message)
check "the log says so too" grep -q "berth: claude.ai refused" "$dir/log"
check "it has no link, which wouldn't work" test "$(session status | jq .link)" = null
check "Remote Control signs off, so the app doesn't show it" eventually grep -q "signed off" "$dir/calls"
sleep 0.6
check "it doesn't keep trying with the same login" starts 1
session login
check "signing in happens where Claude Code doesn't ask for trust" \
    jq -e --arg d "$(cat "$dir/login-cwd")" --arg home "$(cd "$dir/home" && pwd -P)" --arg base "$dir/home" \
    '.projects[$base + ($d | ltrimstr($home))].hasTrustDialogAccepted' "$dir/home/.claude.json"
check "and not in the checkout, where a single session would go on with it" \
    not test "$(cat "$dir/login-cwd")" = "$(cd "$dir/home/src/harbor" && pwd -P)"
rm "$dir/refusal"
echo " " >>"$dir/login/.credentials.json"
check "it tries again after a new login" eventually state_is connected
check "and has nothing left to say" test "$(message)" = null
kill $session
check "and stops when asked to" eventually ended $session

setup refused-again
login
touch "$dir/stubborn"
echo "2026-12-27T10:20:10.759Z [DEBUG] [bridge] Session creation failed with status 403: elevated session requires a trusted device" >"$dir/refusal"
refused_retry=1 launch="exec" session run >"$dir/log" 2>&1 &
session=$!
check "it also fails when Remote Control doesn't stop when asked to" eventually state_is failed
rm "$dir/refusal" "$dir/stubborn"
check "it also tries again after a while" eventually state_is connected
kill $session
eventually ended $session

setup hiccup
login
echo "2026-12-27T10:20:10.759Z [DEBUG] [bridge] Session creation failed with status 500: oops" >"$dir/refusal"
launch="exec" session run >"$dir/log" 2>&1 &
session=$!
eventually state_is connected
sleep 0.5
check "another error doesn't take a session down that Claude Code keeps up" state_is connected
kill $session
eventually ended $session

setup late
login
printf '[DEBUG] %s\n' "[bridge:init] Created initial session session_1" \
    "[bridge] Session creation failed with status 403: no" >"$dir/refusal"
launch="exec" session run >"$dir/log" 2>&1 &
session=$!
eventually state_is connected
sleep 0.5
check "nor does a refusal once there is a session, which may be in use" state_is connected
kill $session
eventually ended $session

single() { run BERTH_REMOTE_CONTROL=single "$@"; }
begins() { [ "$(grep -c -- "--remote-control" "$dir/calls")" = "$1" ]; }
at() { echo "2026-12-27T10:20:10.758Z [DEBUG] $1"; }
no_device=$(at "[code-session] Session create failed 403: elevated session requires a trusted device"
    at "[bridge:repl] handleStateChange state=failed detail=\"Session creation failed (server 403)\"")

setup single
login
launch="exec" single BERTH_BRANCH=dev "$here/berth-session" run >"$dir/log" 2>&1 &
session=$!
check "a single session connects" eventually state_is connected
check "and is ready" session ready
check "with a link to itself" test "$(session status | jq -r .link)" = "https://claude.ai/code/session_abc123"
check "it runs with a terminal, a title and the permission mode" \
    grep -q -- "^claude --remote-control harbor (dev) .*--permission-mode default" "$dir/calls"
check "nothing asks about the MCP servers of the repository" \
    grep -q -- "--remote-control.*enableAllProjectMcpServers" "$dir/calls"
check "it doesn't accept to skip permissions when that isn't set" \
    not grep -q skipDangerousModePermissionPrompt "$dir/calls"
check "the log has the link" logged "berth: connected: https://claude.ai/code/session_abc123" 1
check "and not the screen" logged "a screen" 0
check "nor that there was nothing to continue yet" logged "stopped before it connected" 0
at "[bridge:repl] handleStateChange state=reconnecting" >"$dir/more"
sleep 0.4
check "it leaves a lost connection to Claude Code" state_is connected
at "[bridge:repl] handleStateChange state=failed detail=\"gone\"" >"$dir/more"
check "one that is lost for good shows" eventually state_is starting
at "[bridge:repl] handleStateChange state=connected" >"$dir/more"
check "but may still come back" eventually state_is connected
check "without a new start" begins 2
touch "$dir/crash"
check "it starts again when it ends" eventually begins 3
check "with the same conversation" grep -q -- "--continue --remote-control" <(tail -n 1 "$dir/calls")
eventually state_is connected
kill $session
check "it stops when asked to" eventually ended $session
check "and signs off" grep -q "signed off" "$dir/calls"

setup single-broken
login
printf "\033[31merror: option '--permission-mode <mode>' argument 'x' is invalid.\033[0m\r\n" >"$dir/broken"
launch="exec" single "$here/berth-session" run >"$dir/log" 2>&1 &
session=$!
check "a single session that ends when it starts says why in the log, in plain text" \
    eventually grep -q "stopped before it connected.* error: option '--permission-mode <mode>' argument 'x' is invalid. *$" "$dir/log"
check "without what it says when there is nothing to continue" logged "No conversation" 0
rm "$dir/broken"
check "it soon tries again" eventually state_is connected
kill $session
eventually ended $session

setup single-killed
login
touch "$dir/conversation" "$dir/broken"
mkdir -p "$dir/home/.claude/projects/harbor" && touch "$dir/home/.claude/projects/harbor/1.jsonl"
launch="exec" single "$here/berth-session" run >"$dir/log" 2>&1 &
session=$!
check "a single session that was killed when it started tries again" eventually begins 3
rm "$dir/broken"
eventually state_is connected
check "and never leaves its conversation for a new one" not grep -q "^claude --remote-control" "$dir/calls"
kill $session
eventually ended $session

setup single-other
login
mkdir -p "$dir/home/.claude/projects/harbor" && touch "$dir/home/.claude/projects/harbor/1.jsonl"
launch="exec" single "$here/berth-session" run >"$dir/log" 2>&1 &
session=$!
check "a transcript that can't be continued doesn't keep a single session from starting" eventually state_is connected
kill $session
eventually ended $session

setup single-reworded
login
echo "Nothing here" >"$dir/nothing"
launch="exec" single "$here/berth-session" run >"$dir/log" 2>&1 &
session=$!
check "nor does another way to say that there is nothing to continue" eventually state_is connected
kill $session
eventually ended $session

setup single-stopped
login
: >"$dir/refusal"
launch="exec" single "$here/berth-session" run >"$dir/log" 2>&1 &
session=$!
eventually grep -q "^claude --remote-control" "$dir/calls"
sleep 0.3
kill $session
check "a single session stops while it starts" eventually ended $session
check "which is no reason to log its screen" logged "stopped before it connected" 0

setup single-lost
login
launch="exec" single BERTH_CONNECT_SECONDS=1 "$here/berth-session" run >"$dir/log" 2>&1 &
session=$!
eventually state_is connected
at "[bridge:repl] handleStateChange state=failed detail=\"gone\"" >"$dir/more"
check "one that stays lost is started again" eventually begins 3
check "the log says why" grep -q "lost the connection: \"gone\"" "$dir/log"
kill $session
eventually ended $session

setup single-refused
login
echo "$no_device" >"$dir/refusal"
launch="exec" single BERTH_PERMISSION_MODE=bypassPermissions "$here/berth-session" run >"$dir/log" 2>&1 &
session=$!
check "a refused single session has not failed before it was refused" eventually grep -q -- "--remote-control" "$dir/calls"
touch "$dir/conversation"
check "a single session that claude.ai refuses has failed" eventually state_is failed
check "it says what claude.ai said, and what to do" \
    grep -q "elevated session requires a trusted device.*exec -it .* -- berth-session login" <(message)
check "and not to do what is done already" not grep -q "remoteControl" <(message)
check "skipping permissions was accepted by setting it" grep -q skipDangerousModePermissionPrompt "$dir/calls"
rm "$dir/refusal"
echo " " >>"$dir/login/.credentials.json"
check "a single session tries again after a new login" eventually state_is connected
kill $session
eventually ended $session

setup single-offline
login
{ at "[code-session] Session create request failed: no route"; at "[bridge:repl] handleStateChange state=failed detail=\"x\""; } >"$dir/refusal"
launch="exec" single "$here/berth-session" run >"$dir/log" 2>&1 &
session=$!
check "a single session that can't reach claude.ai says so in the log" \
    eventually grep -q "could not connect: Session create request failed: no route" "$dir/log"
rm "$dir/refusal"
check "and soon tries again" eventually state_is connected
kill $session
eventually ended $session

setup single-asked
login
: >"$dir/refusal"
launch="exec" single BERTH_CONNECT_SECONDS=1 "$here/berth-session" run >"$dir/log" 2>&1 &
session=$!
check "a single session that waits for an answer has failed" eventually state_is failed
check "it says what is on the screen, in plain text" grep -q "within 1 seconds.*a screen that asks *$" <(message)
kill $session
check "a session that waits to try again stops when asked to" eventually ended $session

setup main
main() { run BERTH_REPO= BERTH_CLONE_URL= BERTH_MAIN_MCP=http://berth.test:8080/mcp BERTH_TOKEN=s3cret-berth "$@"; }
main_state_is() { [ "$(main "$here/berth-session" status | jq -r .state)" = "$1" ]; }
: >"$dir/install.sh"
launch="exec" main "$here/berth-session" run >"$dir/log" 2>&1 &
session=$!
check "the main session waits for a login" eventually main_state_is waiting_for_login
login
check "and connects once there is one" eventually main_state_is connected
check "under its own name, without worktrees" grep -q -- "remote-control --name main --spawn same-dir" "$dir/calls"
check "in a directory of its own" test "$(cd "$dir/home/main" && pwd -P)" = "$(cat "$dir/cwd")"
check "which is trusted" jq -e --arg d "$dir/home/main" '.projects[$d].hasTrustDialogAccepted' "$dir/home/.claude.json"
check "it has berth's tools" jq -e '.mcpServers.berth == {type: "http", url: "http://berth.test:8080/mcp",
    headers: {Authorization: "Bearer ${BERTH_TOKEN}"}}' "$dir/home/.claude.json"
check "and keeps the token out of its files" not grep -rq s3cret-berth "$dir/home"
check "it waited for berth" grep -q "healthz" "$dir/calls"
check "it has no git login" not grep -q "^gh " "$dir/calls"
check "and nothing to lose" test "$(main "$here/berth-session" status | jq -c .unsaved)" = "[]"
kill $session
check "it stops when asked to" eventually ended $session

setup main-alone
login
touch "$dir/offline"
launch="exec" main BERTH_MAIN_WAIT_SECONDS=1 BERTH_REMOTE_CONTROL=single "$here/berth-session" run >"$dir/log" 2>&1 &
session=$!
check "the main session starts without berth when that stays away" eventually main_state_is connected
check "and says so" grep -q "berth doesn't answer at http://berth.test:8080/mcp" "$dir/log"
check "it can be a single session" grep -q -- "^claude --remote-control main " "$dir/calls"
kill $session
eventually ended $session

setup guard
engine_with() { echo "$1" >"$dir/map"; run BERTH_UID_MAP="$dir/map" BERTH_DOCKER_DIR="$dir/d" "$here/berth-engine" run; }
check "the engine refuses to be root on the node" not engine_with "0 0 4294967295"
check "and says why" grep -q "root on the node" <(engine_with "0 0 4294967295" 2>&1)
check "and does so before it touches anything" test ! -e "$dir/d"
check "it refuses when it can't tell" grep -q "root on the node" <(run BERTH_UID_MAP="$dir/none" "$here/berth-engine" run 2>&1)
answer=$(printf 'GET /v1/info HTTP/1.1\r\nHost: x\r\n\r\n' | run "$here/berth-engine" rootlesskit)
check "Docker is told there is no RootlessKit to publish ports" \
    jq -e '.networkDriver.driver == "none" and .portDriver == null' <<<"${answer##*$'\n'}"

exit $failed
