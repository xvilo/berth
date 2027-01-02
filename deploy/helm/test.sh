#!/bin/bash
# Checks what the chart renders for both ways to log in to GitHub, for
# other git hosts, and for metrics on and off. Needs helm, jq and yq.
set -uo pipefail
cd "$(dirname "$0")/berth" || exit
failed=0

check() {
    local what=$1
    shift
    if "$@" >/dev/null 2>&1; then echo "ok   $what"; else echo "FAIL $what"; failed=1; fi
}
not() { ! "$@"; }
render() { helm template berth . -n berth "$@"; }
has() { grep -qF -- "$2" <<<"$1"; }

token=$(render -f ci/test-values.yaml)
check "a token Secret reaches berth's config" has "$token" "name: github"
check "a token Secret needs no rights on Secrets" not has "$token" "resources: [secrets]"
check "a token Secret mounts no key" not has "$token" "berth-github-app"
check "a token Secret configures no App" not has "$token" "githubApp"

app=$(render -f ci/app-values.yaml)
check "the App reaches berth's config" has "$app" 'clientId: "Iv23liExample"'
check "the App leaves out the token Secret" not grep -qx " *githubTokenSecret:" <<<"$app"
check "the key is mounted where the config says" test \
    "$(sed -n 's/.*privateKeyFile: //p' <<<"$app")" = \
    "$(sed -n 's/.*mountPath: \(.*github-app\)$/\1/p' <<<"$app")/private-key.pem"
check "the key comes from its Secret" has "$app" "secretName: github-app"
check "the App may write Secrets, not read them" grep -A1 -F "resources: [secrets]" <<<"$app"
check "and nothing more" test "$(grep -A1 -F "resources: [secrets]" <<<"$app" | tail -1 | xargs)" = "verbs: [create, update]"
check "GitHub's own API is the default" not has "$app" "apiUrl"
check "the API can be another one" has \
    "$(render -f ci/app-values.yaml --set session.github.app.apiUrl=http://fake)" 'apiUrl: "http://fake"'

check "an App ID stays a whole number" has \
    "$(render -f ci/app-values.yaml -f - <<<'session: { github: { app: { clientId: 1234567 } } }')" \
    'clientId: "1234567"'

check "both is an error" not render -f ci/app-values.yaml --set session.github.existingSecret=github
check "neither is an error" not render --set auth.existingSecret=a
check "an App without a key is an error" not render -f ci/app-values.yaml --set session.github.app.existingSecret=
check "a key without an App is an error" not render -f ci/app-values.yaml --set session.github.app.clientId=

render_json() { render "$@" | yq -o json -I 0; }
check_json() { check "$1" jq -se "$3" <<<"$2"; }

off=$(render_json -f ci/test-values.yaml) || exit
on=$(render_json -f ci/metrics-values.yaml) || exit
open=$(render_json -f ci/metrics-values.yaml --set networkPolicy.allowMetricsFrom=null) || exit
both=$(render_json -f ci/metrics-values.yaml --set 'networkPolicy.allowFrom[0].podSelector.matchLabels.app=agent') || exit

service='map(select(.kind == "Service" and .metadata.name == "berth-metrics"))[0]'
container='map(select(.kind == "Deployment"))[0].spec.template.spec.containers[0]'
policy='map(select(.kind == "NetworkPolicy" and .metadata.name == "berth"))'
rule() { echo "${policy}[0].spec.ingress[] | select(.ports[0].port == $1)"; }

check_json "nothing about metrics unless asked" "$off" 'tostring | contains("etrics") | not'
check_json "berth listens on the metrics port" "$on" \
    "${container}.env | any(.name == \"BERTH_METRICS_LISTEN\" and .value == \"0.0.0.0:9090\")"
check_json "the metrics service points at that port" "$on" \
    "($service.spec.ports[0].targetPort) as \$name | $container.ports | any(.name == \$name and .containerPort == 9090)"
check_json "the metrics service gets its annotations" "$on" \
    "${service}.metadata.annotations[\"prometheus.io/scrape\"] == \"true\""
check_json "berth's own service doesn't offer metrics" "$on" \
    'map(select(.kind == "Service" and .metadata.name == "berth"))[0].spec.ports | length == 1'
check_json "metrics can be limited without limiting MCP" "$on" \
    "($(rule 9090) | .from | length == 1) and ($(rule 8080) | has(\"from\") | not)"
check_json "both can be limited" "$both" \
    "($(rule 9090) | .from[0] | has(\"namespaceSelector\")) and ($(rule 8080) | .from[0] | has(\"podSelector\"))"
check_json "no policy on berth when neither is limited" "$open" "$policy | length == 0"
check_json "sessions keep the same way out" "$on$off" \
    'map(select(.kind == "NetworkPolicy" and .metadata.name == "berth-sessions").spec) | length == 2 and .[0] == .[1]'
check_json "no more rights in the cluster" "$on$off" \
    'map(select(.kind == "Role").rules) | length == 2 and .[0] == .[1]'

docker=$(render_json -f ci/docker-values.yaml) || exit
config='map(select(.kind == "ConfigMap"))[0].data["config.yaml"]'
says() { check "$1" grep -qx "$3" <(jq -sr "$config" <<<"$2" | yq "$4"); }
says "a session gets Docker when it asks" "$off" onRequest .session.docker.mode
says "that is without rules" "$off" null '.rules[0].docker'
never=$(render_json -f ci/test-values.yaml --set session.docker.mode=never) || exit
says "nothing about Docker when nobody may have it" "$never" null .session.docker
rule=$(render_json -f ci/test-values.yaml --set session.docker.mode=never -f - <<<'rules: [{ repos: [my-user/app], docker: onRequest }]') || exit
says "a rule can allow it" "$rule" ghcr.io/xvilo/berth-docker '.session.docker.image | split(":") | .[0]'
says "for no other repository" "$rule" never .session.docker.mode
says "all can have Docker" "$docker" always .session.docker.mode
says "a rule can forbid it" "$docker" never '.rules[0].docker'
check "another mode is an error" not render -f ci/test-values.yaml --set session.docker.mode=on
check "also in a rule" not render -f ci/test-values.yaml --set 'rules[0].docker=on'
says "nothing about Remote Control unless it is another way" "$off" null .session.remoteControl
single=$(render_json -f ci/test-values.yaml --set session.remoteControl=single) || exit
says "all sessions can be single ones" "$single" single .session.remoteControl
single=$(render_json -f ci/docker-values.yaml --set 'rules[0].remoteControl=single' --set session.remoteControl=null) || exit
says "or those of a rule, also with values from before" "$single" single '.rules[0].remoteControl'
check "another way is an error" not render -f ci/test-values.yaml --set session.remoteControl=bg
check "in a rule too" not render -f ci/test-values.yaml --set 'rules[0].remoteControl=bg'
# What --reuse-values leaves after an upgrade from a chart without Docker, and
# from one that had "enabled".
older() { render -f ci/test-values.yaml --set session.docker.mode=null "$@" 2>&1; }
check "values from before Docker still work" render -f ci/test-values.yaml --set session.docker=null
check "allowing it with those is an error that helps" grep -q "no image.*reset-then-reuse-values" \
    <(older --set session.docker.image=null --set 'rules[0].docker=always')
says "Docker that was off stays off" "$(older --set session.docker.enabled=false | yq -o json -I 0)" null .session.docker
check "Docker that was on is an error that helps" grep -q "session.docker.mode" <(older --set session.docker.enabled=true)
for was in true false; do
    check "enabled: $was in your own values too" grep -q "session.docker.mode" \
        <(render -f ci/test-values.yaml --set session.docker.enabled=$was 2>&1)
    check "and docker: $was in a rule" grep -q "docker: $was is now" \
        <(render -f ci/test-values.yaml --set "rules[0].docker=$was" 2>&1)
done
says "the engine is of the same version as berth" "$docker" \
    "ghcr.io/xvilo/berth-docker:$(yq .appVersion Chart.yaml)" .session.docker.image
says "a memory limit for the engine" "$docker" 4Gi .session.docker.resources.limits.memory
check_json "sessions and their engines have the same limited way out" "$docker" \
    'map(select(.kind == "NetworkPolicy" and .metadata.name == "berth-sessions"))[0].spec
        | .ingress == [] and .podSelector.matchExpressions[0].values == ["berth-session", "berth-docker"]'
check_json "Docker takes no more rights in the cluster" "$docker$off" \
    'map(select(.kind == "Role").rules) | length == 2 and .[0] == .[1]'

main=$(render_json -f ci/main-values.yaml) || exit
no_main=$(render_json -f ci/main-values.yaml --set main.enabled=false) || exit
set='map(select(.kind == "StatefulSet"))[0]'
pod="$set.spec.template.spec"
env_is() { check_json "$1" "$main" "$pod.containers[0].env | map(select(.name == \"$2\").value) == [$3]"; }
check_json "there is a main session by default" "$off" "$set.metadata.name == \"berth-main\""
check_json "it runs the image of the sessions" "$off" \
    "$pod.containers[0].image == \"ghcr.io/xvilo/berth-session:$(yq .appVersion Chart.yaml)\""
check_json "with the login of the sessions" "$off" "$pod.volumes | any(.persistentVolumeClaim.claimName == \"berth-login\")"
check_json "an install doesn't wait until somebody signed in" "$off" "$pod.containers[0] | has(\"readinessProbe\") | not"
check_json "it has no way into the Kubernetes API" "$off" "$pod.automountServiceAccountToken == false"
check_json "berth doesn't take it for one of its sessions" "$off" \
    "$set.spec.template.metadata.labels | .[\"app.kubernetes.io/name\"] == \"berth-main\" and (has(\"app.kubernetes.io/managed-by\") | not)"
env_is "it knows where berth is" BERTH_MAIN_MCP '"http://berth.berth.svc:8080/mcp"'
env_is "its variables go before those of sessions" TZ '"Europe/Paris"'
env_is "which it has too" LANG '"C.UTF-8"'
env_is "it connects the way sessions do" BERTH_REMOTE_CONTROL '"single"'
env_is "it has a permission mode of its own" BERTH_PERMISSION_MODE '"auto"'
env_is "Kubernetes fills in nothing in its settings" BERTH_CLAUDE_SETTINGS \
    '"{\"env\":{\"AT\":\"$$(HOME)\"},\"model\":\"opus\"}"'
check_json "it uses the storage class of sessions" "$main" \
    'map(select(.kind == "PersistentVolumeClaim" and .metadata.name == "berth-main"))[0].spec.storageClassName == "fast"'
check_json "it reaches berth, and otherwise what sessions do" "$main" \
    'map(select(.kind == "NetworkPolicy")) | (map(select(.metadata.name == "berth-sessions"))[0].spec.egress) as $sessions
        | map(select(.metadata.name == "berth-main"))[0].spec.egress
        | .[:-1] == $sessions and .[-1].to[0].podSelector.matchLabels["app.kubernetes.io/name"] == "berth"'
check_json "berth lets it in when not everybody may" "$main" \
    "$(rule 8080) | .from | length == 2 and .[1].podSelector.matchLabels[\"app.kubernetes.io/name\"] == \"berth-main\""
check_json "it takes no more rights in the cluster" "$main$no_main" \
    'map(select(.kind == "Role").rules) | length == 2 and .[0] == .[1]'
check_json "it can be left out" "$no_main" 'tostring | contains("berth-main") | not'
check "values from before there was one still work" render -f ci/test-values.yaml --set main=null
check "a variable of berth's own is an error" not render -f ci/test-values.yaml --set main.env.BERTH_TOKEN=a

skills=$(render_json -f ci/skills-values.yaml) || exit
says "no skills unless asked, which an older berth wouldn't know" "$off" null .session.skills
says "plugins reach berth's config" "$skills" document-skills '.session.skills.plugins[0].install[0]'
says "so do repositories, with their token" "$skills" my-org-skills '.session.skills.repos[1].tokenSecret.name'
check "text arrives as it was written" test "$(jq -sr "$config" <<<"$skills" | yq '.session.skills.text.changelog')" = \
    "$(yq .session.skills.text.changelog ci/skills-values.yaml)"
says "a rule can add some" "$skills" my-org/app-skills '.rules[0].skills.repos[0].repo'
one=$(render_json -f ci/test-values.yaml -f - <<<'session: { skills: { text: { a: b } } }') || exit
says "one kind is enough" "$one" b .session.skills.text.a
check "values from before skills still work" render -f ci/test-values.yaml --set session.skills=null
check_json "skills take no more rights in the cluster" "$skills$off" \
    'map(select(.kind == "Role").rules) | length == 2 and .[0] == .[1]'

settings=$(render_json -f ci/settings-values.yaml) || exit
says "no Claude settings unless asked, which an older berth wouldn't know" "$off" null .session.claudeSettings
check "Claude settings arrive as they were written" test "$(jq -sr "$config" <<<"$settings" | yq -o json .session.claudeSettings)" = \
    "$(yq -o json .session.claudeSettings ci/settings-values.yaml)"
says "a rule can add some" "$settings" true '.rules[0].claudeSettings.attribution.sessionUrl'
check "values from before Claude settings still work" render -f ci/test-values.yaml --set session.claudeSettings=null

hosts=$(render_json -f ci/hosts-values.yaml) || exit
says "no other hosts unless asked, which an older berth wouldn't know" "$off" null .gitHosts
says "GitLab reaches berth's config" "$hosts" gitlab '.gitHosts["gitlab.com"].type'
says "with its token" "$hosts" gitlab-token '.gitHosts["gitlab.com"].tokenSecret.name'
says "which is under token unless it says otherwise" "$hosts" "token pat" \
    '[.gitHosts["gitlab.com", "git.example.com:8443"].tokenSecret.key] | join(" ")'
says "GitHub Enterprise can have an App" "$hosts" 1234567 '.gitHosts["github.example.com"].app.clientId'
says "a host can have no token of its own" "$hosts" null '.gitHosts["gitlab.example.org"].tokenSecret'
says "github.com can be left out" "$hosts" "null null" '[.session.githubTokenSecret, .session.githubApp] | join(" ") | sub("^ $", "null null")'
says "a rule has a token for any host" "$hosts" my-project '.rules[0].tokenSecret.name'
keys=$(jq -sr "$config" <<<"$hosts" | yq -o json -I 0 '[.gitHosts[].app.privateKeyFile | select(. != null)]')
check_json "each App's key is mounted where the config says" "$hosts" \
    "[($container.volumeMounts[] | select(.name | startswith(\"git-app\")).mountPath + \"/private-key.pem\")] | sort == ($keys | sort) and length == 2"
check_json "each key comes from its own Secret" "$hosts" \
    "$container as \$c | map(select(.kind == \"Deployment\"))[0].spec.template.spec.volumes
        | map(select(.name | startswith(\"git-app\")).secret | [.secretName, .items[0].key]) | sort
        == [[\"acme-app\", \"key.pem\"], [\"example-app\", \"private-key.pem\"]]"
check_json "an App on any host may write Secrets, not read them" "$hosts" \
    'map(select(.kind == "Role"))[0].rules | map(select(.resources == ["secrets"]).verbs) == [["create", "update"]]'
gitlab=$(render_json -f ci/test-values.yaml --set session.gitHosts.gitlab\\.com.type=gitlab) || exit
check_json "a host with a token takes no more rights" "$gitlab$off" \
    'map(select(.kind == "Role").rules) | length == 2 and .[0] == .[1]'
check "values from before other hosts still work" render -f ci/test-values.yaml --set session.gitHosts=null
wrong() {
    check "$1 is an error" grep -q "session.gitHosts: .*a.test" \
        <(render -f ci/test-values.yaml -f - <<<"session: { gitHosts: { a.test: { $2 } } }" 2>&1)
}
wrong "a host without a type" "existingSecret: a"
wrong "an unknown type" "type: gitea"
wrong "an App on GitLab" "type: gitlab, app: { clientId: a, existingSecret: a }"
wrong "an App and a token on one host" "type: github, existingSecret: a, app: { clientId: a, existingSecret: a }"
wrong_port=$(render -f ci/test-values.yaml --set 'session.gitHosts.a\.test:8443.type=github' 2>&1)
check "a port with GitHub is an error" has "$wrong_port" "a.test:8443 has a port"
check "but not the usual one" render -f ci/test-values.yaml --set 'session.gitHosts.a\.test:443.type=github'
none=$(render_json -f ci/hosts-values.yaml --set session.github=null) || exit
says "github.com can be null too" "$none" null .session.githubTokenSecret
wrong "an App without a key on another host" "type: github, app: { clientId: a }"

exit $failed
