# berth

Claude Code sessions on your own Kubernetes cluster, one pod per git
repository, started by asking for one. Repositories can be on GitHub, GitHub
Enterprise, GitLab.com and [GitLab of your own](#gitlab-and-github-enterprise).

You install berth and sign in once. A session called `main` is then in your Claude
app. You tell it "start a session for my-user/app", and it asks berth, over MCP.
berth starts a pod that clones the repository, is logged in where it is hosted, and
connects with [Remote Control](https://code.claude.com/docs/en/remote-control).
A moment later the new session is in your Claude app and on
[claude.ai/code](https://claude.ai/code).

```
Claude app ── claude.ai ── main session
                               │ MCP
                               ▼
                             berth ── Kubernetes API
                               │ one StatefulSet per session
                               ▼
Claude app ── claude.ai ── session pod: checkout, gh or glab, claude remote-control
```

Pods only connect outwards, so there is nothing to expose.

berth is not made or endorsed by Anthropic.

## Tools

| Tool | |
|---|---|
| `start_session(repo, branch?, access?, docker?)` | Starts a session, or returns the one there already is for that repository and branch. `repo` is `owner/name` on github.com, and elsewhere a URL or `gitlab.com/group/name`. With a [GitHub App](#a-github-app-instead-of-a-token), `access` can be `read`. With `docker`, the session gets a [Docker engine](#docker) |
| `list_sessions()` | |
| `session_status(id)` | State, link, work that isn't pushed yet, last log lines, and how its [Docker](#docker) engine is doing |
| `stop_session(id, discard_work?)` | Deletes pod and checkout. Refuses while there is work that isn't pushed, unless `discard_work` is set |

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

The GitHub token is best a fine-grained one with read and write access to
contents, pull requests, issues and workflows of just those repositories. Every
session gets this same token. If you'd rather give each session its own, use a
GitHub App.

### Sign in to Claude, once

```sh
kubectl -n berth exec -it berth-main-0 -- claude auth login
```

`main` then shows up in your Claude app. Ask it for a session. If it doesn't show
up, `kubectl -n berth logs berth-main-0` says why.

Remote Control needs a full claude.ai login; API keys and `claude setup-token`
don't work. All sessions use this one. When it expires after some weeks, do it
again.

**Trusted devices.** An organization, or your own account, can
[require trusted devices](https://code.claude.com/docs/en/remote-control#trusted-devices)
for Remote Control. claude.ai then refuses to start sessions: they are `failed`, and
their message in `session_status` and `list_sessions` says so. Two things are needed:

```yaml
session:
  remoteControl: single # or in a rule, for some repositories
```

and a sign-in with this, in the pod of `main` or any session:

```sh
kubectl -n berth exec -it berth-main-0 -- berth-session login
```

That opens Claude Code's own `/login`, which makes the pod a trusted device;
`claude auth login` doesn't. Leave with `/exit` afterwards. The session tries again
within seconds. Claude Code's documentation also asks for a sign-in of at most 18
hours old in this case, so a session that starts later can be refused until you
sign in again.

`single` starts `claude --remote-control` instead of `claude remote-control`, because
the latter (seen in 2.1.358) doesn't tell claude.ai which device it is on when it
starts a session. The differences:

| | `server`, the default | `single` |
|---|---|---|
| Sessions in the app | Several, new ones each in a worktree of their own | One, in the checkout |
| The link | To all of them | To that one |
| After a restart of the pod | The same environment | The same session, with its conversation |

Sessions that already run stay as they are; stop them and start them again. An image
of your own needs a `berth-session` base image from the same version as berth, or
later.

### The main session

`main` has berth's tools, and no repository or git login. It isn't one of
berth's sessions: it doesn't count for `maxSessions`, and the tools don't list or
stop it. Its conversations are on a volume of its own, which stays after
`helm uninstall`.

```yaml
main:
  permissionMode: default
  claudeSettings: # its own; session.claudeSettings is for the others
    permissions:
      allow: [mcp__berth__start_session] # starts sessions without asking you first
```

It takes the image, `remoteControl`, `env`, `nodeSelector` and storage class from
`session`, and follows `networkPolicy.extraEgress`. Skills and rules don't apply to
it. Changing its settings, or upgrading berth, restarts it.

To use a Claude Code of your own in the cluster instead, or as well, tell it about
berth. `main.enabled: false` leaves `main` out; then sign in in the pod of the
first session, and don't use `helm install --wait` if your storage class binds
volumes on first use.

```sh
claude mcp add --scope user --transport http berth \
  http://berth.berth.svc:8080/mcp --header "Authorization: Bearer <token>"
```

**Upgrading from before 0.7.0:** you get a `main` too, unless you set
`main.enabled: false` or use `--reuse-values`. It uses the login that is there.

### A GitHub App instead of a token

With a GitHub App, berth makes a token for each session that only works for
that session's repository. GitHub ends such a token after an hour. berth
renews it while the session runs and revokes it when the session stops.

1. [Create the App](https://github.com/settings/apps/new?url=https%3A%2F%2Fgithub.com%2Fxvilo%2Fberth&public=false&webhook_active=false&metadata=read&contents=write&pull_requests=write&issues=write&workflows=write&actions=read&checks=read&statuses=read).
   The link fills in the permissions; you choose a name, and can change the
   rest. For an App that belongs to an organization, put
   `organizations/<name>/` before `settings` in the link.
2. On the App's page, note the client ID and generate a private key. Your
   browser downloads it as a `.pem` file.
3. Choose "Install App" and pick the repositories. A private App can only be
   installed on the account that owns it. For repositories of another owner,
   make the App public and install it there too, or give them a
   `tokenSecret` in a [rule](#rules-per-repository).
4. Give berth the key, and delete the downloaded file:

   ```sh
   kubectl -n berth create secret generic github-app --from-file=private-key.pem=<file>.pem
   ```

5. Set this in place of `session.github.existingSecret`:

   ```yaml
   session:
     github:
       app:
         clientId: Iv23...
         existingSecret: github-app
   ```

The repository still has to be in `allowedRepos`. If the App isn't installed on
it, `start_session` says so and starts nothing.

- A session may do what the App may do. One started with `access: read` can
  only read the code, and can't open issues or pull requests.
- Commits have the name and email from `session.git`. Pull requests and
  comments come from the App's bot account.
- `git` and `gh` read the current token each time they run. Other tools can
  read it from the file in `$BERTH_GITHUB_TOKEN_FILE`. There is no `GH_TOKEN`.
- The token can't read other private repositories, such as submodules.
- Images of your own need a `berth-session` base image from the same version as
  berth, or later.
- berth reads the private key when it starts, so restart it after you replace
  the key.
- Running sessions keep the kind of login they started with. Stop those that
  use the App before you go back to a fixed token, because their token is no
  longer renewed then.

### GitLab and GitHub Enterprise

Add any number of hosts by their domain, next to `session.github` or instead of
it:

```yaml
allowedRepos:
  - my-user/*                       # github.com
  - gitlab.com/my-group/**          # ** also matches the groups in it
  - github.example.com/my-org/*
session:
  gitHosts:
    gitlab.com:
      type: gitlab
      existingSecret: gitlab
    gitlab.example.com:
      type: gitlab
      existingSecret: my-gitlab
    github.example.com:
      type: github
      existingSecret: my-enterprise
```

```sh
kubectl -n berth create secret generic gitlab --from-literal=token=glpat-...
```

Then ask for `gitlab.com/my-group/app`, or paste the repository's URL. A name
without a host is always on github.com, also in `allowedRepos` and rules: `**`
there is all of github.com, and `gitlab.com/**` all of gitlab.com. The host itself
can't have stars.

- **On GitLab**, the token needs the scopes `api` and `write_repository`. A
  personal one gives every session all you can reach. One of a group or project
  can do less; set it for some repositories with `tokenSecret` in a
  [rule](#rules-per-repository). Sessions have
  [`glab`](https://docs.gitlab.com/cli/) for merge requests and issues.
- **On GitHub Enterprise**, a [GitHub App](#a-github-app-instead-of-a-token) works
  too. Make it on your own server, and set `app` as in `session.github` in place of
  `existingSecret`. berth finds the API at `https://<host>/api/v3`, or at
  `https://api.<host>` for a domain on `ghe.com`; `apiUrl` can say otherwise.
- **`access: read`** needs a GitHub App, so GitLab doesn't have it. There, a rule
  with a token that can only read does the same.
- **A session only gets the token of its own host.** It can't push to another, or
  read private repositories there. One exception: `gh` also offers it to
  another host if a command names one. From GitHub Enterprise Server that is any host
  but github.com and `ghe.com`, and from a domain of `ghe.com` it is just those two.
- **On a private address:** the NetworkPolicy keeps sessions from private networks.
  Make an exception for the server:

  ```yaml
  networkPolicy:
    extraEgress:
      - to: [{ ipBlock: { cidr: 10.1.2.3/32 } }]
        ports: [{ protocol: TCP, port: 443 }]
  ```

- **A certificate of your own authority** isn't trusted by itself. Add it in a
  session image of your own. With a GitHub App, berth's image needs it too.
- The server has to answer on `https://`, at the root of its domain. A port is part
  of the name, `gitlab.example.com:8443`, and only works with GitLab, since `gh`
  can't handle one. SSH isn't used.
- Images of your own need a `berth-session` base image from the same version as
  berth, or later.

### amd64 and arm64

All images are built for `linux/amd64` and `linux/arm64`, and a session can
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

## Docker

Ask for a session with Docker, and the Claude that starts it sets `docker` in
`start_session`. It can also do so by itself when it sees that the work needs
containers.

Such a session gets a real Docker engine of its own, in a second pod on the
same node. `docker run`, `docker build`, compose and Testcontainers work as on
your own machine: `-v $PWD:/app` is the checkout, and a published port answers
on localhost. A session that already runs without Docker can't get it later:
berth then says to stop that one and start it again.

You decide who can have it, and a rule can change that for some repositories:

```yaml
session:
  docker:
    mode: onRequest # the default; always gives it to all sessions, never to none
rules:
  - repos: [my-user/app]
    docker: always
```

It needs Kubernetes 1.33, containerd 2.0, runc 1.2 and Linux 6.3 or later, and a
`session.volume.storageClass` that isn't NFS. Most nodes need no setup, but some
distributions, such as Talos, limit user namespaces until you raise
`user.max_user_namespaces`, and kind needs what
[`test/e2e/run.sh`](test/e2e/run.sh) does to its node. A namespace that enforces
the `baseline` or `restricted` Pod Security Standard refuses it. When the engine
doesn't start, `session_status` says why, or which `kubectl` command does.

**Upgrading from before 0.5.0:** `session.docker.enabled` is now
`session.docker.mode`, and `docker: true` and `docker: false` in a rule are now
`docker: always` and `docker: never`. The chart refuses the old ones. You can
also leave them out, and let sessions ask. With `helm upgrade`, use
`--reset-then-reuse-values` instead of `--reuse-values`, or the new settings are
missing. Sessions that run keep the Docker they have, unless it is now `never`:
then an engine that goes away doesn't come back.

- **Files:** only what is under `/home/agent` is shared. `-v /tmp/x:/x` gives an
  empty directory.
- **Ports:** TCP only, and not those of containers with `--network host`.
  Containers can't reach a server that runs in the session itself, also not as
  `host.docker.internal`: that is the engine's pod. A port can refuse
  connections for up to about half a second after its container starts.
- **Limits:** `session.docker.resources` holds for the engine and all its
  containers together. Those on one container, such as `docker run -m 1g`, are
  accepted but do nothing. If they use too much memory together, the engine and
  all its containers are stopped, and `session_status` says so.
- **Disk:** if images, containers and volumes together go over
  `session.docker.storageSize`, Kubernetes replaces the engine with an empty one.
  `docker system prune` makes room.
- **Ulimits:** a container can't have higher ones than the engine's pod. One that
  asks for more doesn't start, such as with the `memlock: -1` in compose files for
  Elasticsearch.
- **User ids** in images go up to 65535. An image with files of a higher one
  can't be unpacked.
- **Room:** the engine has to fit on the node its session is on. If it doesn't,
  it waits until there is room.
- **Files of a container's own user**, such as a database's in `./data`, hold up
  `stop_session` when git can't read them. Add them to `.gitignore`.
- **SELinux:** untested on nodes that enforce it for containers. Both pods use one
  volume, and could lose access to it.
- **What doesn't last:** images, containers and Docker's own volumes go when the
  engine's pod restarts and when the session stops. `stop_session` doesn't warn
  about them.
- **Images of your own** for sessions need a `berth-session` base image from the
  same version as berth, or later.

## Skills

A session uses the [skills](https://code.claude.com/docs/en/skills) in its
repository. berth can give sessions more, in three ways. Use any of them, or mix
them:

```yaml
session:
  skills:
    plugins: # as with "claude plugin install"
      - marketplace: anthropics/skills
        install: [document-skills]
    repos: # git repositories with skills
      - repo: my-org/skills
        ref: v1 # a branch, tag or commit
        skills: [review, deploy] # leave out for all of them
        tokenSecret: { name: my-org-skills, key: token }
    text:
      changelog: |
        ---
        description: Writes the changelog. Use before a release.
        ---
        List what changed since the last tag, one line each.
```

- **Plugins** come from any marketplace that `claude plugin marketplace add`
  takes. They can also bring commands, hooks and MCP servers.
- **Repositories** are `owner/name` on github.com, `host/group/name` on one of
  your [other hosts](#gitlab-and-github-enterprise), or any `https://` address. berth
  takes every directory with a `SKILL.md` in `skills/`, else in
  `.claude/skills/`, else anywhere; `path` makes it look in one directory only. A
  repository that isn't a plugin marketplace belongs here too, such as those for
  `npx skills add`.
- **A private repository** needs a token that can read it:

  ```sh
  kubectl -n berth create secret generic my-org-skills --from-literal=token=github_pat_...
  ```

  Without `tokenSecret`, a session uses its own token. That works if it is a fixed
  one that covers the repository, on the same host, but not with a GitHub App.
- **Text** is the whole `SKILL.md` of a skill, up to 100 KiB.

Every start of a pod gets the repositories again, so a restart brings what is new
in them. Plugins stay as they were installed. Sessions that already run keep the
settings they started with; stop them and start them again for others.

What fails is in the session's log, and never keeps it from starting. If a
repository can't be reached, the session uses the skills of last time. A skill
goes before one of the same name in the session's repository, as with all
personal skills.

## Claude Code's settings

`session.claudeSettings` takes any of Claude Code's
[settings](https://code.claude.com/docs/en/settings-reference), as in
`~/.claude/settings.json`. This leaves Claude out of commits and pull requests:

```yaml
session:
  claudeSettings:
    attribution:
      commit: "" # no Co-Authored-By
      pr: "" # no "Generated with Claude Code"
      sessionUrl: false # no link to the session
```

- Every start of a pod adds them to the user settings in the session's volume.
  What else is in that file stays, but a setting changed there goes back to the
  one here. Lists add up.
- They are user settings, so the repository's own `.claude/settings.json` goes
  before them. Its `CLAUDE.md` can also still ask for an attribution.
- Claude Code skips the whole file, with all other settings in it, if a value is
  of the wrong kind. The session still starts, and its log says which value.
- `session.permissionMode` goes before `permissions.defaultMode`.
- **No secrets.** They would be readable in a ConfigMap and in the session's
  StatefulSet. Use `envFromSecrets` instead of `env` for those.

Sessions that already run keep the settings they started with. An image of your
own needs a `berth-session` base image from the same version as berth, or later.

## Rules per repository

```yaml
rules:
  - repos: [my-org/*]
    tokenSecret: { name: my-org-github, key: token }
    image: ghcr.io/my-org/session:1
    envFromSecrets: [my-org-env]
    permissionMode: auto
    remoteControl: single
    docker: always
    resources: { limits: { memory: 16Gi } }
    skills: { repos: [{ repo: my-org/skills }] }
    claudeSettings: { model: opus }
```

All rules that match apply, in order. Skills, environment variables and Claude
Code's settings add to what is there; the rest replaces it. In `claudeSettings`,
`null` takes a setting of all sessions away. `tokenSecret` is for the host the
repository is on; `githubTokenSecret`, its older name, only counts on github.com. An
image of your own should be built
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
| `berth_session_starts_total` | `outcome` | `started`, `existing`, `invalid`, `not_allowed`, `limit_reached`, `still_stopping`, `access_not_limited`, `docker_not_allowed`, `without_docker`, `github`, `error` |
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
  read and remove sessions. They can give a session a [Docker](#docker) engine,
  unless `session.docker.mode` is `never`, but not choose what else is in a pod.
- The main session has that token, so whoever can use it in your Claude app can do
  the same. It has no git token or Kubernetes credentials, and its NetworkPolicy is
  that of sessions, plus berth. Sessions can't reach berth, but code in one can read
  the Claude login they share, and with it get at anything on that account, `main`
  included.
- **A session trusts its repository.** Nobody is there to answer Claude Code's
  trust question, so berth answers it: the repository's own hooks and settings
  apply. Code in a session can read your Claude login and the session's git
  token. Only allow repositories you trust.
- Session pods have no Kubernetes credentials, and a NetworkPolicy keeps them
  from the cluster and private networks. `networkPolicy.extraEgress` makes
  exceptions.
- berth's Role covers its own namespace only. It can't read Secrets, but can
  start pods that use them, so give berth a namespace of its own.
- A GitHub App adds two things. berth may create and overwrite Secrets in its
  namespace, all of them, because a Role can't limit that to the ones berth
  makes. And berth's pod holds the App's private key, which gives access to
  every repository the App is installed on. Sessions don't get that key, and
  berth puts no token in its answers or its log.
- A [skill](#skills) tells Claude what to do with everything a session can reach,
  and a plugin can run code. Only add those you trust, and set a `ref` to a commit
  to get no changes unseen. Code in a session can read the token of a
  `tokenSecret`, so use one that can only read that repository.
- A [Docker](#docker) engine is root in a user namespace of its own, which is
  nobody on the node, and refuses to start without one. It isn't privileged, but
  code in it reaches more of the kernel than a session does. It sees the
  session's home volume, not your Claude login or a token from a GitHub App.
  The NetworkPolicy holds for its containers too. But they can take another IP
  address, and a network plugin that recognizes pods only by address, such as
  the one in k3s, then no longer stops them.
- When berth restarts it no longer knows the tokens it made before. Every
  session gets a new one, and the old ones end by themselves within the hour.

## What this depends on

Sharing one login between containers, and answering the first-run questions in
advance, aren't documented by Anthropic. Both work with Claude Code 2.1.358;
a later version may change that. All of it is in
[`session/berth-session`](session/berth-session).

`helm uninstall` leaves running sessions, the login volume and the volume of `main`
in place.

## Development

```sh
cargo test            # berth, against an in-memory Kubernetes API
session/test.sh       # the session script, against a local git repository
deploy/helm/test.sh   # what the chart renders
docker build -t berth-session session && session/test-image.sh berth-session   # its image, with the real Claude Code
docker build -t berth:e2e . && test/e2e/run.sh   # all of it, in a kind cluster, with Docker in Docker
```
