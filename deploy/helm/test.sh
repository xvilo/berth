#!/bin/bash
# Checks what the chart renders for both ways to log in to GitHub. Needs helm.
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

exit $failed
