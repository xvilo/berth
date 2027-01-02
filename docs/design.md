# Design

berth starts Claude Code sessions on Kubernetes, one pod per git repository,
when a Claude Code agent asks for one over MCP.

## How it works

```
phone ─ claude.ai ─ main session
                         │ MCP over HTTP, bearer token
                         ▼
                    berth (Rust) ── Kubernetes API
                         │ one StatefulSet per session
                         ▼
        pod octo-harbor-a1b2 ── outbound ── claude.ai ─ phone
          /home/agent  own volume: checkout, transcripts, Claude Code
          /login       shared volume: Claude login only
          git token    from a Secret, or a file berth renews; only for its own host
```

**MCP tools**

| Tool | Behaviour |
|---|---|
| `start_session(repo, branch?, access=write, docker=false)` | Checks the allowlist and session limit, creates the session, returns at once. An existing session for that repo + branch is returned instead of duplicated, with the access it already has. `read` needs a GitHub App. `docker` adds an engine, if the settings allow it |
| `list_sessions()` | Repo, branch, state, age |
| `session_status(id)` | `starting`, `waiting_for_login`, `connected` or `failed`, with link and last log lines, and why when it failed |
| `stop_session(id, discard_work=false)` | Removes pod and volume. Refuses when there is uncommitted or unpushed work, or when that can't be checked, unless `discard_work` is true |

**Why a StatefulSet per session:** at most one pod, restarted after a reboot, and `persistentVolumeClaimRetentionPolicy.whenDeleted: Delete` removes the volume with it. All state is in labels and annotations, so berth needs no database.

**Session start (entrypoint)**
1. Log git in to the repository's host (`gh auth setup-git`, or a credential helper for other hosts and token files), set git name and email, clone if there is no checkout yet
2. Install Claude Code into the home volume if it's missing or doesn't run, such as after a move to a node with another architecture; it updates itself there
3. Merge `hasCompletedOnboarding`, `remoteDialogSeen` and `projects[<dir>].hasTrustDialogAccepted` into `~/.claude.json`, so nothing prompts
4. Add `BERTH_CLAUDE_SETTINGS` to `~/.claude/settings.json`, if there are any
5. Get the skills from `BERTH_SKILLS`, if there are any
6. Wait until the shared login is valid
7. Loop `claude remote-control --name <repo> --spawn worktree --permission-mode <mode>`, or `claude --continue --remote-control <repo>` for a single session; the pod is ready once it reports connected

**When claude.ai refuses a session,** Claude Code shows its link and looks connected.
Only its debug log has the 403, so `berth-session` reads that:

- It goes to a file descriptor, not a file. Claude Code gives each session a log
  next to its own, which can't be made next to `/dev/fd/3`, and a copy of what is
  said in `~/.claude/child-logs`, which can't be made when that is a file. Both
  would grow for as long as a session runs.
- Remote Control is stopped, or the app would show a session that can't be used.
  It starts again when the shared login changes, and otherwise every five minutes.
- Only a 403 counts, and only before the first session is there. After other errors
  Claude Code goes on by itself, and later somebody may be at work.

Seen with Claude Code 2.1.358, against a stand-in for claude.ai that answers as
the real one did. None of it is documented, and if it changes, such a session
looks connected again, as before.

**A single session** (`remoteControl: single`) is there for trusted devices. With
`claude remote-control`, Claude Code 2.1.358 sends its device token when it registers
the environment, but not when it starts a session, and claude.ai answers that with
the 403. `claude --remote-control` sends it when it connects to its session.

- **Not `claude --bg`,** which needs no terminal. Such a session belongs to a
  supervisor of Claude Code's own, which usually stops it after about an hour without work.
  Then it is gone from the app, and nobody can wake it from there. In the
  foreground it stops, starts and signs off as the server does.
- **`script` gives it a terminal,** with input that never comes. Its screen is
  only logged when it ends before it connects. What `berth-session` knows comes from
  the debug log: the session, whether it is connected, and why not.
- **Nobody can answer a question on that screen.** The known ones are answered: MCP
  servers of the repository, which the server starts without asking too, and
  `bypassPermissions`, which somebody chose in berth's settings. With any other, it
  doesn't connect within two minutes; it has then failed, and the message has the
  text on the screen.
- **`--continue` brings it back** after a restart, with the same link. It takes the
  last conversation in the checkout, also after `/clear`. So `berth-session login`
  runs in another directory. Before the first message there is nothing to continue,
  and a restart gives a new link. Only then does it start without: when Claude Code
  says so, or when there is no transcript at all. After any other early end, such as
  when it was killed, it tries `--continue` again.
- **When it ends before it connects,** as with a setting that it doesn't accept, the
  log has the text on the screen, and it is tried again as usual.
- **When Claude Code gives up on the connection,** it gets two minutes to come back,
  as Claude may be at work, and then starts again.

Tested with the real Claude Code against a stand-in for claude.ai, in each permission
mode. Whether claude.ai accepts it is known from one organization with trusted
devices, where the same command worked by hand.

**Config** (Helm values → config file): allowed repos (globs, empty = none), max sessions (5), image, volume size, resources, permission mode (`default`). Docker on request. Per-repo rules can override image, Docker, env, `envFrom` secrets, resources and token secret. The last one matters because a fine-grained token covers one owner, so `acme-labs` needs its own.

## The main session

A StatefulSet in the chart, with the session image. `berth-session` skips git when
`BERTH_MAIN_MCP` is set, and adds berth to Claude Code's MCP servers.

- **From the chart, not from berth.** It has to follow upgrades and changed
  settings. berth has no right to change a StatefulSet, and doesn't need it now. The
  price is that it has no skills: how those reach a pod is in berth.
- **Not one of berth's sessions.** It has other labels, so it can't be stopped with
  the tools it uses itself, and doesn't take a place of `maxSessions`.
- **No readiness probe.** It waits for a person to sign in. `helm --wait` and Flux
  would call the install failed after some minutes, and might undo it. It is also the
  first to use the login volume, which so binds during the install.
- **The same login** as the sessions, so there is one sign-in.
- **The token is in its environment.** Claude Code fills in `${BERTH_TOKEN}` when it
  connects, and its config only has that name.
- **It waits a minute for berth** before it connects, since both start together after
  an upgrade or a reboot.

## Git hosts

`session.github` is about github.com, and `session.gitHosts` has any others by
domain, as GitHub or GitLab.

- **Names:** `owner/name` is on github.com, as before there were others. Elsewhere
  the host goes in front. The same name is in `allowedRepos`, rules, annotations
  and answers, and the id of a session has the host in its hash. So nothing
  changed for sessions on github.com, down to the manifest.
- **The type is said, not guessed.** A domain doesn't tell, and asking the server
  would need berth to reach it.
- **A pattern is for one host,** which is github.com if it has none in front. So
  `allowedRepos` and rules with `**` from before don't reach other hosts.
- **One token per session,** that of the repository's host. `githubTokenSecret` in a
  rule only counts on github.com, as its name says, also when the rule is for other
  hosts too.
- **The token is in the variable that `gh` or `glab` reads for that host.** On GitHub
  Enterprise Server that is `GH_ENTERPRISE_TOKEN`, which `gh` never sends to
  github.com, but does send to another server if a command names one. On a domain of
  `ghe.com` it wants `GH_TOKEN`, and uses that for github.com too. `glab` sends its token to every host in its config,
  and the one it makes itself has gitlab.com. So `berth-session` writes one with only
  the session's host.
- **No port with GitHub.** `gh` leaves it out when it looks for the host among the
  remotes of a checkout, and then finds none.
- **berth talks to a host only for a GitHub App.** It sends the version of the API to
  github.com only: a server refuses versions that it doesn't know.
- **An unknown host** in `allowedRepos` or a rule is an error at start. In
  `start_session` the answer has the hosts berth does know.

## GitHub App tokens

`session.github` is a Secret with a fixed token, or a GitHub App. With an App:

- **Start:** berth asks GitHub for the repository's installation, then for a
  token for that one repository. Without an installation nothing is created.
  The StatefulSet comes next, then the Secret with the token, because the Secret
  needs the StatefulSet's uid as its owner to be removed with it. The pod waits
  for the Secret. If a step fails, the StatefulSet is removed and the token
  revoked.
- **Redirects aren't followed.** A renamed repository may have a name that isn't
  in `allowedRepos`.
- **Renewal:** once a minute berth replaces tokens with less than 30 minutes
  left. A failure is logged and tried again the next minute, and doesn't affect
  other sessions. The kubelet can take a minute or two to update the file in the
  pod, so the old token isn't revoked at that point.
- **After a restart** berth knows no tokens, since it can't read Secrets. It
  gives every session a new one right away.
- **Stop:** after the check for unsaved work the StatefulSet is deleted, then
  every token of the session that is still valid is revoked. A failure to revoke
  is only logged.
- **In the pod** the token is a mounted file, because an environment variable
  can't change in a running process. `git` has a credential helper and
  `/usr/local/bin/gh` is a wrapper, and both read the file on each use. A `gh`
  that comes before it in `PATH`, such as one from mise, doesn't get the token.
- **Access** is in the `berth/access` annotation. Only App sessions have it, and
  it is how berth knows which ones to renew.
- **Rights:** `create` and `update` on Secrets. `patch` would make renewal
  simpler, but its answer holds the whole Secret, so it can read any of them.

## Skills

`session.skills` and `skills` in rules reach the pod as `BERTH_SKILLS`, in JSON, and
a variable for each text. `berth-session` gets them itself. So berth needs no
rights on ConfigMaps and no way out to other git hosts.

- **Plugins:** `claude plugin install <name> --marketplace <source>`. It needs no
  login, and does nothing when the plugin is there.
- **Repositories** are fetched into `~/.berth/skills`, without history. Each
  skill is a link to there in `~/.claude/skills`. A start only removes links that
  point there, so skills that somebody made in the session stay.
- **Tokens** are mounted files, and only used for their own repository. The
  Secret is optional for the pod: Kubernetes would otherwise not start it.
- **A failure is only logged.** Skills are extra, and GitHub being down
  shouldn't keep a session from starting.

## Claude Code's settings

`session.claudeSettings` and `claudeSettings` in rules reach the pod as
`BERTH_CLAUDE_SETTINGS`, in JSON, and `berth-session` merges them into the user
settings.

- **Not checked by berth**, which would have to follow Claude Code's schema.
  Claude Code skips a file with a wrong value, and nobody is at a terminal to
  see that, so `berth-session` logs what `claude doctor` has against it.
- **Not `claude remote-control --settings`.** That goes before the repository's
  own settings, isn't there for a `claude` that somebody runs in the pod, and
  changes other defaults of sessions started from a claude.ai project.
- **Nothing is ever taken out of the file.** The values of a session don't change
  after its start, and a new one has a new volume.

## Docker

With `docker`, a session gets a second StatefulSet with a Docker engine, owned
by the session's own, so it goes when the session goes.

```
session pod ── /home/agent: one volume, on one node ── engine pod
  docker ─────── .berth/docker/docker.sock ─────────── dockerd
  localhost:5432 ── .berth/docker/port-5432.sock ───── published port
```

- **The one who starts a session asks, the settings allow.** Only they know what the
  work needs, and a list of repositories in the settings has to be kept up. So
  `mode` is `onRequest` unless set to `always` or `never`, and a rule can change it.
- **No Docker for a session that runs.** It would need other environment variables
  in its pod, so a restart, and berth has no right to change a StatefulSet. When
  Docker is asked and the session has none, that is an error: returning the session
  as it is would look as if it had Docker.
- **Not containers in the session's pod.** Kubernetes can only add ephemeral
  ones, which can't be removed, limited or given part of a volume.
- **Not a pod per container.** Build, compose and Testcontainers want Docker's
  whole API, and built images would need a registry the nodes can pull from.
- **Not a sidecar.** The engine needs `hostUsers: false` to not be root on the
  node. That goes for a whole pod, and such a pod can't mount NFS, which is what
  the shared login is on many clusters. Apart, it doesn't see the login at all.
- **Sockets on the volume, no network.** Only the two pods can reach them, so
  there is no port to protect and the NetworkPolicy has no exception.
  `berth-ports` runs in both pods and follows `docker events`. The session opens
  a port only once its socket is there, because a connection that is taken and
  dropped looks like a service that is up.
- **Same node.** The engine must be where the session is. A new session pod only
  prefers the engine's node, since at first there is none. If it ends up
  elsewhere, the engine would hold the volume and keep it from starting, so
  berth, which looks once a minute, removes the engine and starts it again.
- **No cgroups.** containerd gives a container its own writable ones only with a
  setting on the node, and runc 1.3 then hands them over only with the systemd
  driver. Privileged pods get those of the node, which the user namespace
  rightly protects. So Docker runs in rootless mode, which does without.
- **RootlessKit isn't there.** In that mode Docker asks it once whether it
  publishes ports, and doesn't start without an answer. `berth-engine` answers
  no. This isn't documented, so the image fixes Docker's version.
- **Name:** `docker--` and the hash of the session's id. An id may already be as
  long as the name of a StatefulSet can be.
- **Rights:** none that berth didn't have.

Checked on 2026-12-26 with Kubernetes 1.35.6, containerd 2.1.6 and Docker 29.10.2
on arm64, with the volume on Longhorn: run, build, compose, published ports, files
both ways and a new engine pod.

## Security

- The main session holds the berth token and the shared Claude login, with no git token or Kubernetes rights. It chooses repo and branch, and whether there is a Docker engine if the settings allow one, never pod specs
- berth gets a Role in its own namespace: StatefulSets, pods, logs, exec (for the unpushed-work check). No right to read Secrets, though it can start pods that mount them. With a GitHub App it can also create and overwrite them, and holds the App's key
- Docker engine pods: root in their own user namespace only, no service account token, the same NetworkPolicy. They have `NET_ADMIN` in their own network, which Docker needs, so that policy only holds with a network plugin that doesn't let a pod use another address
- Session pods: non-root, no service account token, and a NetworkPolicy allowing DNS and internet but no LAN or cluster addresses, with a configurable exception list
- **Accepted risk:** code in any session can read the shared Claude login and that session's git token. Trust is pre-accepted, so a repo's own Claude hooks run unasked. The allowlist is the guard

## Statistics

`/metrics` is Prometheus text, off by default. A collector scrapes it, so berth
needs no address to push to and does nothing different when nobody listens.

- **Its own port and service, no token.** Scrapers expect none, and this keeps
  the page away from whoever can reach the MCP port. So it holds no names: a
  repository per series would also make a new series for each one ever started
- **Collected in the background.** Only a pod knows whether it waits for a
  login, and asking takes an exec. berth lists the sessions every 30 seconds and
  asks just the pods that run but aren't ready, all at once, 10 seconds at most.
  A stuck pod costs one `unknown`, and scrapes and tools never wait for it
- **No guesses.** If the list fails, or is older than three rounds, the session
  gauges are left out rather than 0 or old. `berth_sessions_readable` says so
- **Time until connected** is from the StatefulSet's creation to the pod's
  `Ready` transition, so it doesn't depend on the 30 seconds. Sessions that were
  seen waiting for a login are left out: that measures a person

## Checked before building

On 2026-12-26, with Claude Code 2.1.358, two containers sharing one login volume:

- `CLAUDE_SECURESTORAGE_CONFIG_DIR` moves just the credentials, so each session
  keeps its own `~/.claude`. Undocumented.
- Remote Control also wants the account in `~/.claude.json`, which signing in
  writes in one container only. `berth-session` copies its two ids from the
  shared credentials.
- With the trust and Remote Control questions answered in `~/.claude.json`, it
  connects without a terminal.
- Refresh tokens rotate. Containers that refresh one after the other or at the
  same moment both keep working.
- After a restart the same environment and session come back.

## Not in v1

Idle cleanup, a web UI, and sending a first prompt
along with the start (Remote Control has no documented way to do it).
