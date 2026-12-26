# Design

berth starts Claude Code sessions on Kubernetes, one pod per GitHub repository,
when a Claude Code agent asks for one over MCP.

## How it works

```
phone ─ claude.ai ─ your Claude Code
                         │ MCP over HTTP, bearer token
                         ▼
                    berth (Rust) ── Kubernetes API
                         │ one StatefulSet per session
                         ▼
        pod octo-harbor-a1b2 ── outbound ── claude.ai ─ phone
          /home/agent  own volume: checkout, transcripts, Claude Code
          /login       shared volume: Claude login only
          GitHub       GH_TOKEN from a Secret, or a token file berth renews
```

**MCP tools**

| Tool | Behaviour |
|---|---|
| `start_session(repo, branch?, access=write)` | Checks the allowlist and session limit, creates the session, returns at once. An existing session for that repo + branch is returned instead of duplicated, with the access it already has. `read` needs a GitHub App |
| `list_sessions()` | Repo, branch, state, age |
| `session_status(id)` | `starting`, `waiting_for_login`, `connected` or `failed`, with link and last log lines |
| `stop_session(id, discard_work=false)` | Removes pod and volume. Refuses when there is uncommitted or unpushed work, or when that can't be checked, unless `discard_work` is true |

**Why a StatefulSet per session:** at most one pod, restarted after a reboot, and `persistentVolumeClaimRetentionPolicy.whenDeleted: Delete` removes the volume with it. All state is in labels and annotations, so berth needs no database.

**Session start (entrypoint)**
1. Log git in to GitHub (`gh auth setup-git`, or a credential helper that reads the token file), set git name and email, clone if there is no checkout yet
2. Install Claude Code into the home volume if it's missing or doesn't run, such as after a move to a node with another architecture; it updates itself there
3. Merge `hasCompletedOnboarding`, `remoteDialogSeen` and `projects[<dir>].hasTrustDialogAccepted` into `~/.claude.json`, so nothing prompts
4. Wait until the shared login is valid
5. Loop `claude remote-control --name <repo> --spawn worktree --permission-mode <mode>`; the pod is ready once it reports connected

**Config** (Helm values → config file): allowed repos (globs, empty = none), max sessions (5), image, volume size, resources, permission mode (`default`). Per-repo rules can override image, env, `envFrom` secrets, resources and GitHub token secret. The last one matters because a fine-grained token covers one owner, so `acme-labs` needs its own.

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

## Security

- The main agent holds only the berth token, with no Kubernetes rights. It chooses repo and branch, never pod specs
- berth gets a Role in its own namespace: StatefulSets, pods, logs, exec (for the unpushed-work check). No right to read Secrets, though it can start pods that mount them. With a GitHub App it can also create and overwrite them, and holds the App's key
- Session pods: non-root, no service account token, and a NetworkPolicy allowing DNS and internet but no LAN or cluster addresses, with a configurable exception list
- **Accepted risk:** code in any session can read the shared Claude login and that session's GitHub token. Trust is pre-accepted, so a repo's own Claude hooks run unasked. The allowlist is the guard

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

GitLab, idle cleanup, a web UI, and sending a first prompt
along with the start (Remote Control has no documented way to do it).
