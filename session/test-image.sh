#!/bin/bash
# Runs a berth-session image with the real Claude Code, then puts the binary of
# the other architecture in its volume, as if the pod had moved. Needs docker.
set -euo pipefail
image=$1
name=berth-session-test-$$
trap 'docker rm -f $name >/dev/null 2>&1; docker volume rm $name >/dev/null 2>&1' EXIT

step() { echo "--- $*"; }
fail() {
    echo "FAIL: $*" >&2
    docker logs --tail 30 $name >&2 || true
    exit 1
}
inside() { docker exec $name bash -c "$1"; }
installs() { docker logs $name 2>&1 | grep -c "berth: installing Claude Code" || true; }
started() {
    for _ in $(seq 90); do
        [ "$(docker logs $name 2>&1 | grep -c "no Claude login yet")" -lt "$1" ] || return 0
        sleep 1
    done
    fail "didn't get to waiting for a login"
}

case "$(docker image inspect -f '{{.Architecture}}' "$image")" in
    amd64) arch=amd64 machine=x86_64 other=arm64 ;;
    arm64) arch=arm64 machine=aarch64 other=x64 ;;
    *) fail "unexpected architecture" ;;
esac

step "the tools run on $arch"
docker run --rm --entrypoint bash "$image" -ec '
    git --version; gh --version; glab --version; jq --version; rg --version; mise --version; cc --version
    docker --version; docker buildx version; docker compose version; socat -V' >/dev/null
[ "$(docker run --rm --entrypoint uname "$image" -m)" = $machine ] || fail "not running as $machine"
docker run --rm --entrypoint bash "$image" -ec "
    [ \"\$MISE_DATA_DIR\" = ~/.local/share/mise-$arch ]
    [[ :\$PATH: == *:\$MISE_DATA_DIR/shims:* ]]" || fail "mise's tools aren't kept per architecture"

step "gh takes the token of another host, and only there"
gh_token() { docker run --rm --entrypoint gh -e GH_HOST=git.test -e GH_ENTERPRISE_TOKEN=one "$image" auth token "$@"; }
[ "$(gh_token)" = one ] || fail "no token"
if gh_token --hostname github.com; then fail "github.com gets it too"; fi

step "glab takes the token of its own host, and only there"
# Without a network, so the clone fails. glab is set up before that.
glab_login() {
    docker run --rm --network none --entrypoint bash -e BERTH_REPO=a/b -e "BERTH_GIT_HOST=$1" -e "GITLAB_HOST=$1" \
        -e BERTH_GIT_TOKEN_VAR=GITLAB_TOKEN -e GITLAB_TOKEN=one "$image" -c "berth-session run >/dev/null 2>&1
            printf 'protocol=https\nhost=$2\n\n' | glab auth git-credential get"
}
for host in gitlab.test gitlab.test:8443; do
    login=$(glab_login $host $host) || fail "no token for $host"
    grep -qx password=one <<<"$login" || fail "no token for $host: $login"
    if login=$(glab_login $host gitlab.com); then fail "gitlab.com gets the token of $host: $login"; fi
done

step "a new volume gets Claude Code"
skills='{"text": [], "plugins": [{"marketplace": "anthropics/skills", "install": ["document-skills"]}], "repos": [
    {"url": "https://github.com/anthropics/skills.git", "ref": null, "path": null, "skills": ["pdf"], "tokenFile": null}]}'
settings='{"attribution": {"commit": "Made-By: berth", "pr": ""}, "permissions": {"allow": ["Bash(ls) x"]}}'
docker run -d --name $name -v $name:/home/agent --tmpfs /login:mode=0777 \
    -e BERTH_REPO=octocat/Hello-World -e BERTH_PERMISSION_MODE=default -e GH_TOKEN=unused \
    -e CLAUDE_SECURESTORAGE_CONFIG_DIR=/login -e BERTH_SKILLS="$skills" -e BERTH_CLAUDE_SETTINGS="$settings" "$image" >/dev/null
started 1
version=$(inside 'claude --version' | cut -d' ' -f1)
echo "$version"

step "and its skills"
# Not in a pipe: docker exec fails when grep stops reading.
plugins=$(inside 'claude plugin list')
grep -q document-skills@ <<<"$plugins" || fail "no plugin: $plugins"
inside '[ -s ~/.claude/skills/pdf/SKILL.md ]' || fail "no skill"

step "and its settings"
docker logs $name 2>&1 | grep "accept a setting: .*Bash(ls) x" >/dev/null || fail "didn't say which one is wrong"
# Keeps what Claude Code sends, and never answers.
asked=$(inside 'socat -u TCP-LISTEN:8099,bind=127.0.0.1,reuseaddr,fork OPEN:/tmp/asked,creat,append &
    cd ~/src/Hello-World
    ANTHROPIC_API_KEY=none ANTHROPIC_BASE_URL=http://127.0.0.1:8099 timeout 20 claude -p hi </dev/null >/dev/null 2>&1
    kill %1; cat /tmp/asked')
grep -q "Made-By: berth" <<<"$asked" || fail "Claude Code doesn't use them"
if grep -Eq "Co-Authored-By: Claude|Generated with" <<<"$asked"; then fail "there is still an attribution"; fi

step "a restart keeps it"
docker restart -t 5 $name >/dev/null
started 2
[ "$(installs)" = 1 ] || fail "installed it again"

step "a volume from the other architecture gets one that runs"
inside "echo changed >~/src/Hello-World/local
    curl -fsSL --retry 3 -o ~/other https://downloads.claude.ai/claude-code-releases/$version/linux-$other/claude
    chmod +x ~/other && mv ~/other ~/.local/share/claude/versions/$version"
if inside 'claude --version' >/dev/null 2>&1; then fail "the other architecture runs here too, so this shows nothing"; fi
docker restart -t 5 $name >/dev/null
started 3
inside 'claude --version' || fail "still doesn't run"
[ "$(installs)" = 2 ] || fail "expected one more install"
[ "$(inside 'cat ~/src/Hello-World/local')" = changed ] || fail "lost the change"
echo "all good"
