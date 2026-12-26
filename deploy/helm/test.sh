#!/bin/bash
# Renders the chart and checks what the metrics switch adds. Needs helm, jq
# and yq.
set -euo pipefail
cd "$(dirname "$0")/berth"
failed=0

render() { helm template berth . "$@" | yq -o json -I 0; }
check() {
    local name=$1 manifests=$2 filter=$3
    if jq -se "$filter" <<<"$manifests" >/dev/null; then
        echo "ok   $name"
    else
        echo "FAIL $name"
        failed=1
    fi
}

off=$(render -f ci/test-values.yaml)
on=$(render -f ci/metrics-values.yaml)
open=$(render -f ci/metrics-values.yaml --set networkPolicy.allowMetricsFrom=null)
both=$(render -f ci/metrics-values.yaml --set 'networkPolicy.allowFrom[0].podSelector.matchLabels.app=agent')

service='map(select(.kind == "Service" and .metadata.name == "berth-metrics"))[0]'
container='map(select(.kind == "Deployment"))[0].spec.template.spec.containers[0]'
policy='map(select(.kind == "NetworkPolicy" and .metadata.name == "berth"))'
rule() { echo "${policy}[0].spec.ingress[] | select(.ports[0].port == $1)"; }

check "nothing about metrics unless asked" "$off" 'tostring | contains("etrics") | not'
check "berth listens on the metrics port" "$on" \
    "${container}.env | any(.name == \"BERTH_METRICS_LISTEN\" and .value == \"0.0.0.0:9090\")"
check "the metrics service points at that port" "$on" \
    "($service.spec.ports[0].targetPort) as \$name | $container.ports | any(.name == \$name and .containerPort == 9090)"
check "the metrics service gets its annotations" "$on" \
    "${service}.metadata.annotations[\"prometheus.io/scrape\"] == \"true\""
check "berth's own service doesn't offer metrics" "$on" \
    'map(select(.kind == "Service" and .metadata.name == "berth"))[0].spec.ports | length == 1'
check "metrics can be limited without limiting MCP" "$on" \
    "($(rule 9090) | .from | length == 1) and ($(rule 8080) | has(\"from\") | not)"
check "both can be limited" "$both" \
    "($(rule 9090) | .from[0] | has(\"namespaceSelector\")) and ($(rule 8080) | .from[0] | has(\"podSelector\"))"
check "no policy on berth when neither is limited" "$open" "$policy | length == 0"
check "sessions keep the same way out" "$on$off" \
    'map(select(.kind == "NetworkPolicy" and .metadata.name == "berth-sessions").spec) | length == 2 and .[0] == .[1]'
check "no more rights in the cluster" "$on$off" \
    'map(select(.kind == "Role").rules) | length == 2 and .[0] == .[1]'
exit $failed
