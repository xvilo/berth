#!/bin/bash
# Installs the chart in a throwaway kind cluster and drives berth over MCP.
# Needs docker, kind, kubectl, helm, jq, openssl, and a berth:e2e image.
set -euo pipefail
cd "$(dirname "$0")/../.."
cluster="berth-e2e"
work=$(mktemp -d)
# Never the user's own kubeconfig: its current context may be a real cluster.
export KUBECONFIG="$work/kubeconfig"

finish() {
    local code=$?
    if [ $code -ne 0 ]; then
        kubectl -n berth get pods,statefulsets,pvc || true
        kubectl -n berth logs deploy/berth --tail 30 || true
        kubectl -n berth logs berth-main-0 --tail 30 || true
        local engines="-l app.kubernetes.io/name=berth-docker"
        kubectl -n berth describe pods $engines | tail -n 40 || true
        kubectl -n berth logs $engines --tail 40 || true
    fi
    [ -n "${KEEP:-}" ] || kind delete cluster --name $cluster
    rm -rf "$work"
    exit $code
}
trap finish EXIT

step() { echo "--- $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
k() { kubectl -n berth "$@"; }

eventually() {
    for _ in $(seq "${tries:-60}"); do
        "$@" >/dev/null 2>&1 && return
        sleep 1
    done
    fail "timed out: $*"
}

on_node() { docker exec $cluster-control-plane "$@"; }

# From the node: a port-forward can drop in the middle of the test.
call() {
    on_node curl -fsS "http://$berth/mcp" \
        -H "Authorization: Bearer e2e" -H "Content-Type: application/json" \
        -H "Accept: application/json, text/event-stream" -H "MCP-Protocol-Version: 2025-06-18" \
        -d "$(jq -n --arg tool "$1" --argjson args "$2" \
            '{jsonrpc: "2.0", id: 1, method: "tools/call", params: {name: $tool, arguments: $args}}')" |
        jq -c .result
}
stops() {
    local answer
    answer=$(call stop_session "$1")
    [ "$(jq '.isError == true' <<<"$answer")" = false ] || { echo "$answer"; return 1; }
}
state() { call session_status "{\"id\":\"$id\"}" | jq -r .structuredContent.state; }
metric_is() {
    on_node curl -fsS "http://$metrics/metrics" | grep -Fx "$1 $2" >/dev/null
}
state_is() { [ "$(state)" = "$1" ]; }
gone() { ! k get "$1" "$2"; }
in_pod() { k exec "$id-0" -- bash -c "$1"; }

step "cluster and images"
docker image inspect berth:e2e >/dev/null || fail "build berth:e2e first"
docker build -q -t berth-session:e2e -f test/e2e/Dockerfile . &
session_image=$!
docker build -q -t berth-docker:e2e -f session/engine.Dockerfile session &
engine_image=$!
kind get clusters 2>/dev/null | grep -qx $cluster && kind delete cluster --name $cluster
kind create cluster --name $cluster --wait 90s
# kind covers some files in /sys. Linux then allows no new /sys in a user
# namespace, and the engine's pod needs one. Nodes that aren't containers
# themselves have nothing to uncover.
on_node bash -c 'while read -r _ _ _ _ at _; do
    case $at in (/sys/* | /proc/*) [ -d "$at" ] || { echo "uncovering $at"; umount "$at"; } ;; esac
done < <(tac /proc/self/mountinfo)'
wait $session_image
wait $engine_image
kind load docker-image --name $cluster berth:e2e berth-session:e2e berth-docker:e2e

step "install"
kubectl create namespace berth
k create secret generic berth-auth --from-literal=token=e2e
k create secret generic github --from-literal=token=unused
k create secret generic gitlab --from-literal=token=glpat_e2e
# With --wait, which has to work before anybody signed in. The main session is the
# first to use the volumes, and kind's bind when a pod does.
helm install berth deploy/helm/berth -n berth --wait --timeout 3m -f - <<V
image: { repository: berth, tag: e2e }
auth: { existingSecret: berth-auth }
allowedRepos: [me/*, gitlab.test/group/**]
main:
  volume: { size: 100Mi }
  resources: { requests: { memory: 32Mi } }
session:
  image: { repository: berth-session, tag: e2e }
  github: { existingSecret: github }
  gitHosts: { gitlab.test: { type: gitlab, existingSecret: gitlab } }
  volume: { size: 100Mi }
  resources: { requests: { memory: 32Mi } }
  skills:
    repos: [{ repo: anthropics/skills, skills: [pdf], tokenSecret: { name: missing, key: token } }]
    text: { cost: "\$(HOME) costs \$\$5" }
  claudeSettings: { attribution: { commit: "\$(HOME)", pr: "" } }
  docker:
    image: { repository: berth-docker, tag: e2e }
    storageSize: 5Gi
rules:
  - repos: [me/docker]
    skills: { repos: [{ repo: anthropics/skills, skills: [docx] }] }
  - repos: [me/plain]
    docker: never
    remoteControl: single
login: { accessMode: ReadWriteOnce, size: 10Mi }
metrics: { enabled: true }
V
k rollout status deploy/berth --timeout 60s
berth=$(k get svc berth -o jsonpath='{.spec.clusterIP}'):8080
metrics=$(k get svc berth-metrics -o jsonpath='{.spec.clusterIP}'):9090
eventually on_node curl -fsS "http://$berth/healthz"
eventually metric_is berth_sessions_readable 1

in_main() { k exec berth-main-0 -- bash -c "$1"; }
main_is() { in_main "berth-session status" | jq -e ".state == \"$1\""; }

step "the main session waits for the login"
eventually main_is waiting_for_login
[ "$(call list_sessions '{}' | jq '.structuredContent.sessions | length')" = 0 ] || fail "it counts as a session"

step "a repository that isn't allowed is refused"
[ "$(call start_session '{"repo":"other/x"}' | jq .isError)" = true ] || fail "was allowed"

step "Docker is refused where it is not allowed"
[ "$(call start_session '{"repo":"me/plain","docker":true}' | jq .isError)" = true ] || fail "was allowed"

step "a session starts, waits for the login, then connects"
id=$(call start_session '{"repo":"me/app"}' | jq -r .structuredContent.id)
eventually state_is waiting_for_login
eventually metric_is 'berth_sessions{state="waiting_for_login"}' 1
in_pod 'echo "{\"claudeAiOauth\":{\"accountUuid\":\"a\",\"organizationUuid\":\"o\"}}" >/login/.credentials.json'
eventually state_is connected
k wait --for=condition=Ready "pod/$id-0" --timeout 30s

step "that login is the main session's too, which can ask berth"
eventually main_is connected
answer=$(in_main 'jq -n "{jsonrpc: \"2.0\", id: 1, method: \"tools/call\", params: {name: \"list_sessions\", arguments: {}}}" |
    curl -fsS -m 10 "$(jq -r .mcpServers.berth.url ~/.claude.json)" -H "Authorization: Bearer $BERTH_TOKEN" \
        -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" \
        -H "MCP-Protocol-Version: 2025-06-18" -d @-') || fail "can't reach berth"
grep -q me/app <<<"$answer" || fail "unexpected: $answer"
in_main '! timeout 3 bash -c "</dev/tcp/10.96.0.1/443"' || fail "reaches the Kubernetes API"

step "skills are there, and one without its token does no harm"
in_pod 'grep -qxF "\$(HOME) costs \$\$5" ~/.claude/skills/cost/SKILL.md' || fail "not as it was written"
in_pod '! [ -e ~/.claude/skills/pdf ]' || fail "got it without a token"
k logs "$id-0" | grep -q "token for .* isn't there" || fail "didn't say so"

step "Claude Code's settings are there"
in_pod 'jq -r .attribution.commit ~/.claude/settings.json | grep -qxF "\$(HOME)"' || fail "not as they were written"

step "a session that runs without Docker is not passed off as one with it"
call start_session '{"repo":"me/app","docker":true}' | jq -r ".content[0].text" | grep -q "without Docker" || fail "not refused"

step "the pod has no way into the cluster"
in_pod '! [ -e /var/run/secrets/kubernetes.io ]' || fail "has a service account token"
in_pod '! timeout 3 bash -c "</dev/tcp/10.96.0.1/443"' || fail "reaches the Kubernetes API"
in_pod "! timeout 3 bash -c '</dev/tcp/${berth/://}'" || fail "reaches berth"
in_pod "! timeout 3 bash -c '</dev/tcp/${metrics/://}'" || fail "reaches the metrics"
in_pod 'timeout 10 bash -c "</dev/tcp/github.com/443"' || fail "can't reach GitHub"

step "work survives a restart and holds up a stop"
in_pod 'echo x >~/src/app/new'
k delete pod "$id-0" --wait
eventually state_is connected
in_pod '[ "$(cat ~/src/app/new)" = x ]' || fail "lost the change"
if stops "{\"id\":\"$id\"}"; then fail "stop lost work"; fi
k get statefulset "$id" >/dev/null

step "stop with discard_work removes everything but the login"
stops "{\"id\":\"$id\",\"discard_work\":true}" || fail "didn't stop"
eventually gone statefulset "$id"
eventually gone pod "$id-0"
eventually gone pvc "home-$id-0"
k get pvc berth-login >/dev/null

step "a clean session stops without discard_work"
id=$(call start_session '{"repo":"me/app"}' | jq -r .structuredContent.id)
eventually state_is connected
stops "{\"id\":\"$id\"}" || fail "refused a clean session"
eventually gone statefulset "$id"

step "a session that claude.ai refuses says why"
eventually gone pvc "home-$id-0"
id=$(call start_session '{"repo":"me/refused"}' | jq -r .structuredContent.id)
eventually state_is failed
call list_sessions '{}' | jq -r ".structuredContent.sessions[0].message" | grep -q "trusted device.*berth-session login" || fail "no message"
stops "{\"id\":\"$id\"}" || fail "didn't stop"
eventually gone statefulset "$id"

step "a single session runs in a terminal of its own"
eventually gone pvc "home-$id-0"
id=$(call start_session '{"repo":"me/plain"}' | jq -r .structuredContent.id)
eventually state_is connected
call session_status "{\"id\":\"$id\"}" | jq -r .structuredContent.link | grep -qx "https://claude.ai/code/session_e2e" || fail "no link"
stops "{\"id\":\"$id\"}" || fail "refused a clean session"
eventually gone statefulset "$id"

step "a session without Docker has no engine"
[ -z "$(k get statefulsets -l app.kubernetes.io/name=berth-docker -o name)" ] || fail "there is an engine"
eventually gone pvc "home-$id-0"

step "a session with Docker gets an engine of its own"
id=$(call start_session '{"repo":"me/docker","docker":true}' | jq -r .structuredContent.id)
engine=docker--${id##*-}
docker_state() { call session_status "{\"id\":\"$id\"}" | jq -r .structuredContent.docker.state; }
docker_is() { [ "$(docker_state)" = "$1" ]; }
tries=180 eventually docker_is ready
eventually state_is connected
[ "$(call list_sessions '{}' | jq '.structuredContent.sessions | length')" = 1 ] || fail "the engine counts as a session"
k exec "$engine-0" -- sh -c '! grep -Eq "^ *0 +0 " /proc/self/uid_map' || fail "the engine is root on the node"

step "a rule adds skills"
in_pod '[ -s ~/.claude/skills/docx/SKILL.md ] && [ -e ~/.claude/skills/cost ]' || fail "not there"

step "containers share the session's files"
in_pod 'cd ~/src/docker && echo in >one && docker run --rm -v "$PWD:/app" alpine:3 sh -c "cat /app/one; echo out >/app/two"' |
    grep -qx in || fail "the container didn't see the file"
in_pod '[ "$(cat ~/src/docker/two)" = out ]' || fail "the session didn't see the file"
code=0
in_pod 'docker run --rm alpine:3 sh -c "exit 7"' || code=$?
[ $code = 7 ] || fail "exit code $code"

step "published ports answer on localhost, until the container is gone"
in_pod 'docker run -d --name web -p 8088:80 nginx:alpine' >/dev/null
eventually in_pod 'curl -fsS http://localhost:8088 | grep -q nginx'
in_pod 'docker rm -f web' >/dev/null
eventually in_pod '! curl -s http://localhost:8088'

step "build and compose"
in_pod 'mkdir ~/build && cd ~/build && printf "FROM alpine:3\nRUN echo built >/file\n" >Dockerfile
    docker build -q -t built . && [ "$(docker run --rm built cat /file)" = built ]' || fail "build"
in_pod 'mkdir ~/compose && cd ~/compose && cat >compose.yaml <<C
services:
  web: { image: "nginx:alpine" }
  test:
    image: "alpine:3"
    depends_on: [web]
    command: sh -c "for i in 1 2 3 4 5 6 7 8 9; do wget -T 2 -qO- http://web && exit 0; sleep 1; done; exit 1"
C
    docker compose up --exit-code-from test && docker compose down' || fail "compose"

step "containers have no way into the cluster either"
in_container() { in_pod "docker run --rm alpine:3 $1"; }
if in_container "nc -w 3 -z 10.96.0.1 443"; then fail "reaches the Kubernetes API"; fi
if in_container "nc -w 3 -z ${berth/:/ }"; then fail "reaches berth"; fi
in_container "nc -w 10 -z github.com 443" || fail "can't reach GitHub"

step "Docker comes back after either pod restarts"
k delete pod "$id-0" --wait
eventually state_is connected
in_pod 'docker run --rm alpine:3 true' || fail "not after the session's"
k delete pod "$engine-0" --wait
tries=120 eventually in_pod 'docker run --rm alpine:3 true'

step "stop removes the engine too"
stops "{\"id\":\"$id\",\"discard_work\":true}" || fail "didn't stop"
eventually gone statefulset "$engine"
eventually gone pod "$engine-0"
eventually gone pvc "home-$id-0"

step "the statistics say what happened"
eventually metric_is 'berth_sessions{state="connected"}' 0
metric_is 'berth_session_starts_total{outcome="not_allowed"}' 1 || fail "missed the refused start"
metric_is 'berth_session_starts_total{outcome="started"}' 5 || fail "missed a start"
metric_is 'berth_session_stops_total{outcome="unsaved_work"}' 1 || fail "missed the refused stop"
metric_is 'berth_session_stops_total{outcome="discarded"}' 2 || fail "missed the forced stop"
metric_is 'berth_session_stops_total{outcome="stopped"}' 3 || fail "missed the clean stop"
eventually gone pvc "home-$id-0"

git_token() { in_pod "printf 'protocol=https\nhost=${1:-github.com}\n\n' | GIT_TERMINAL_PROMPT=0 git credential fill 2>/dev/null | sed -n s/^password=//p"; }

step "a session on GitLab has the token of GitLab, and no other"
answer=$(call start_session '{"repo":"https://gitlab.test/group/sub/app"}')
[ "$(jq -r .structuredContent.repo <<<"$answer")" = gitlab.test/group/sub/app ] || fail "unexpected: $answer"
id=$(jq -r .structuredContent.id <<<"$answer")
eventually state_is connected
in_pod '[ "$GITLAB_HOST $GITLAB_TOKEN ${GH_TOKEN:-none}" = "gitlab.test glpat_e2e none" ]' || fail "wrong tokens"
[ "$(git_token gitlab.test)" = glpat_e2e ] || fail "git has no token"
[ -z "$(git_token)" ] || fail "git has a token for github.com"
stops "{\"id\":\"$id\"}" || fail "refused a clean session"
answer=$(call start_session '{"repo":"other.test/group/app"}')
grep -q "it knows github.com, gitlab.test" <<<"$answer" || fail "unexpected: $answer"
eventually gone pvc "home-$id-0"

step "switch to a GitHub App"
openssl genrsa -out "$work/key.pem" 2048 2>/dev/null
k create secret generic github-app --from-file=private-key.pem="$work/key.pem"
k create configmap github --from-file=test/e2e/github.py
k create -f - <<Y
apiVersion: v1
kind: Pod
metadata: { name: github, labels: { app: github } }
spec:
  containers:
    - name: github
      image: python:3-alpine
      command: [python, /src/github.py]
      volumeMounts: [{ name: src, mountPath: /src }]
      readinessProbe: { httpGet: { path: /revoked, port: 8080 } }
  volumes: [{ name: src, configMap: { name: github } }]
Y
k expose pod github --port 80 --target-port 8080
k wait --for=condition=Ready pod/github --timeout 120s
helm upgrade berth deploy/helm/berth -n berth --reuse-values \
    --set session.github.existingSecret= --set session.github.app.clientId=e2e \
    --set session.github.app.existingSecret=github-app --set session.github.app.apiUrl=http://github \
    --set 'allowedRepos={me/*,gitlab.test/group/**,github.test/me/*}' \
    --set 'session.gitHosts.github\.test.type=github' --set 'session.gitHosts.github\.test.app.clientId=e2e' \
    --set 'session.gitHosts.github\.test.app.existingSecret=github-app' \
    --set 'session.gitHosts.github\.test.app.apiUrl=http://github'
k rollout status deploy/berth --timeout 60s
eventually on_node curl -fsS "http://$berth/healthz"
berth_can() { kubectl auth can-i "$1" secrets -n berth --as system:serviceaccount:berth:berth; }
berth_can update || fail "can't renew tokens"
for verb in get list watch patch delete; do
    if berth_can $verb; then fail "may $verb Secrets"; fi
done

step "a repository without the App gets no session"
answer=$(call start_session '{"repo":"me/other"}')
grep -q "not installed on me/other" <<<"$answer" || fail "unexpected: $answer"
[ -z "$(k get statefulsets -l app.kubernetes.io/name=berth-session -o name)" ] || fail "left something behind"

step "git and gh use the token of the session"
answer=$(call start_session '{"repo":"me/app","access":"read"}')
[ "$(jq -r .structuredContent.access <<<"$answer")" = read ] || fail "unexpected: $answer"
id=$(jq -r .structuredContent.id <<<"$answer")
eventually state_is connected
in_pod '[ "$(gh)" = ghs_1 ]' || fail "gh has no token"
[ "$(git_token)" = ghs_1 ] || fail "git has no token"
in_pod '! env | grep ghs_' || fail "the token is in the environment"

step "a restarted berth renews it in the running pod"
k rollout restart deploy/berth
k rollout status deploy/berth --timeout 60s
eventually on_node curl -fsS "http://$berth/healthz"
# The kubelet takes up to a minute or two.
tries=180 eventually in_pod '[ "$(gh)" = ghs_2 ]'
[ "$(git_token)" = ghs_2 ] || fail "git still has the old token"

step "stop revokes the token and removes its Secret"
stops "{\"id\":\"$id\"}" || fail "refused a clean session"
on_node curl -fsS "http://$(k get svc github -o jsonpath='{.spec.clusterIP}')/revoked" | grep -q ghs_2 || fail "not revoked"
eventually gone statefulset "$id"
eventually gone secret "$id-github"

step "an App on GitHub Enterprise"
id=$(call start_session '{"repo":"github.test/me/app"}' | jq -r .structuredContent.id)
eventually state_is connected
in_pod '[ "$(gh) $GH_HOST" = "ghs_3 github.test" ]' || fail "gh has no token"
[ "$(git_token github.test)" = ghs_3 ] || fail "git has no token"
stops "{\"id\":\"$id\"}" || fail "refused a clean session"
if k logs deploy/berth | grep ghs_; then fail "a token is in berth's log"; fi
echo "all good"
