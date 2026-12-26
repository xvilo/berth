# berth

Claude Code sessions on your own Kubernetes cluster, one pod per GitHub
repository, started by asking for one.

You tell a Claude Code session "start a session for my-user/app". It asks
berth, over MCP. berth starts a pod that clones the repository, is logged in to
GitHub, and connects with [Remote Control](https://code.claude.com/docs/en/remote-control).
A moment later the new session is in your Claude app and on
[claude.ai/code](https://claude.ai/code).

```
Claude app ── claude.ai ── your Claude Code
                               │ MCP
                               ▼
                             berth ── Kubernetes API
                               │ one StatefulSet per session
                               ▼
Claude app ── claude.ai ── session pod: checkout, gh, claude remote-control
```

Pods only connect outwards, so there is nothing to expose.

berth is not made or endorsed by Anthropic.

## Tools

| Tool | |
|---|---|
| `start_session(repo, branch?)` | Starts a session, or returns the one there already is for that repository and branch |
| `list_sessions()` | |
| `session_status(id)` | State, link, work that isn't on GitHub yet, last log lines |
| `stop_session(id, discard_work?)` | Deletes pod and checkout. Refuses while there is work that isn't on GitHub, unless `discard_work` is set |

A session keeps its volume until it is stopped, so a restart or a moved pod
goes on where it was.

## Install

You need a Claude subscription with Remote Control, a volume type that supports
`ReadWriteMany` for the shared login (or all sessions on one node), and a
network plugin that enforces NetworkPolicies.

```sh
kubectl create namespace berth
kubectl -n berth create secret generic berth-auth --from-literal=token="$(openssl rand -hex 32)"
kubectl -n berth create secret generic github --from-literal=token=github_pat_...
helm install berth oci://ghcr.io/xvilo/charts/berth -n berth -f values.yaml
```

```yaml
# values.yaml
auth:
  existingSecret: berth-auth
allowedRepos:
  - my-user/*
session:
  github:
    existingSecret: github
  git:
    userName: My Name
    userEmail: me@example.com
```

Leave out `--wait` if your storage class binds volumes on first use: the login
volume stays pending until the first session.

The GitHub token is best a fine-grained one with read and write access to
contents, pull requests, issues and workflows of just those repositories.

Then tell your Claude Code about it:

```sh
claude mcp add --scope user --transport http berth \
  http://berth.berth.svc:8080/mcp --header "Authorization: Bearer <token>"
```

### Sign in to Claude, once

Remote Control needs a full claude.ai login; API keys and `claude setup-token`
don't work. The first session waits in `waiting_for_login` until you run:

```sh
kubectl -n berth exec -it <session>-0 -- claude auth login
```

All sessions use that login. When it expires after some weeks, do it again in
any session's pod.

### amd64 and arm64

Both images are built for `linux/amd64` and `linux/arm64`, and a session can
move between nodes of either kind. Its volume moves along, so on the first
start on the other architecture:

- Claude Code is downloaded again, about 350 MB. Checkout, transcripts and
  settings stay as they are.
- Tools from mise are kept per architecture. Run `mise install` once to get
  them for the new one.
- Anything else that was compiled in the volume may not run: build output and
  `node_modules` in the checkout, and what `npm -g`, `pip --user`, `cargo` or
  `rustup` put in the home directory. berth leaves these alone; build or
  install them again.

To avoid that, keep sessions on one architecture with
`session.nodeSelector: { kubernetes.io/arch: amd64 }`.

## Rules per repository

```yaml
rules:
  - repos: [my-org/*]
    githubTokenSecret: { name: my-org-github, key: token }
    image: ghcr.io/my-org/session:1
    envFromSecrets: [my-org-env]
    permissionMode: auto
    resources: { limits: { memory: 16Gi } }
```

All rules that match apply, in order. An image of your own should be built
`FROM ghcr.io/xvilo/berth-session`. That image has [mise](https://mise.jdx.dev)
for languages and tools, which it installs into the session's volume.
[`values.yaml`](deploy/helm/berth/values.yaml) has everything else.

## Statistics

`metrics.enabled: true` serves `/metrics` on port 9090 of a service of its own,
`<release>-metrics`, for Prometheus or an OpenTelemetry collector:

```yaml
receivers:
  prometheus:
    config:
      scrape_configs:
        - job_name: berth
          static_configs:
            - targets: [berth-metrics.berth.svc:9090]
```

| Metric | Labels | |
|---|---|---|
| `berth_sessions` | `state` | Sessions now: `starting`, `waiting_for_login`, `connected`, `failed`, `stopping`, or `unknown` when the pod didn't answer |
| `berth_sessions_readable` | | 0 while berth can't list the sessions; the other gauges about sessions are then absent |
| `berth_session_limit` | | `maxSessions` |
| `berth_oldest_session_created_timestamp_seconds` | | |
| `berth_session_starts_total` | `outcome` | `started`, `existing`, `invalid`, `not_allowed`, `limit_reached`, `still_stopping`, `error` |
| `berth_session_stops_total` | `outcome` | `stopped`, `discarded`, `not_found`, `unsaved_work`, `unchecked`, `error` |
| `berth_session_connect_seconds` | | Histogram: from the start until first connected. Leaves out sessions that waited for a login, and those starting while berth itself restarted |
| `berth_mcp_calls_total` | `tool`, `result` | `ok` or `error`; a refusal is an `error` |
| `berth_mcp_call_duration_seconds` | `tool` | Histogram |
| `berth_kubernetes_errors_total` | `source` | Times the Kubernetes API failed `tools` or the `statistics` |
| `berth_build_info` | `version` | |
| `process_start_time_seconds` | | |

berth looks at the sessions every 30 seconds, however often the page is read.
Counts start at 0 when berth restarts.

The page has no token. It names no repositories, branches or sessions. The
chart's NetworkPolicy keeps session pods from it, and
`networkPolicy.allowMetricsFrom` limits who else can read it.

## Security

- Whoever has berth's token can start sessions for allowed repositories, and
  read and remove sessions. It can't choose what else is in a pod.
- **A session trusts its repository.** Nobody is there to answer Claude Code's
  trust question, so berth answers it: the repository's own hooks and settings
  apply. Code in a session can read your Claude login and the session's GitHub
  token. Only allow repositories you trust.
- Session pods have no Kubernetes credentials, and a NetworkPolicy keeps them
  from the cluster and private networks. `networkPolicy.extraEgress` makes
  exceptions.
- berth's Role covers its own namespace only. It can't read Secrets, but can
  start pods that use them, so give berth a namespace of its own.

## What this depends on

Sharing one login between containers, and answering the first-run questions in
advance, aren't documented by Anthropic. Both work with Claude Code 2.1.358;
a later version may change that. All of it is in
[`session/berth-session`](session/berth-session).

`helm uninstall` leaves running sessions and the login volume in place.

## Development

```sh
cargo test            # berth, against an in-memory Kubernetes API
session/test.sh       # the session script, against a local git repository
deploy/helm/test.sh   # what the chart renders
docker build -t berth-session session && session/test-image.sh berth-session   # its image, with the real Claude Code
docker build -t berth:e2e . && test/e2e/run.sh   # all of it, in a kind cluster
```
