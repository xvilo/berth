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
          GH_TOKEN     from Secret
```

**MCP tools**

| Tool | Behaviour |
|---|---|
| `start_session(repo, branch?)` | Checks the allowlist and session limit, creates the session, returns at once. An existing session for that repo + branch is returned instead of duplicated |
| `list_sessions()` | Repo, branch, state, age |
| `session_status(id)` | `starting`, `waiting_for_login`, `connected` or `failed`, with link and last log lines |
| `stop_session(id, discard_work=false)` | Removes pod and volume. Refuses when there is uncommitted or unpushed work, or when that can't be checked, unless `discard_work` is true |

**Why a StatefulSet per session:** at most one pod, restarted after a reboot, and `persistentVolumeClaimRetentionPolicy.whenDeleted: Delete` removes the volume with it. All state is in labels and annotations, so berth needs no database.

**Session start (entrypoint)**
1. `gh auth setup-git`, set git name and email, clone if there is no checkout yet
2. Install Claude Code into the home volume if it's missing or doesn't run, such as after a move to a node with another architecture; it updates itself there
3. Merge `hasCompletedOnboarding`, `remoteDialogSeen` and `projects[<dir>].hasTrustDialogAccepted` into `~/.claude.json`, so nothing prompts
4. Wait until the shared login is valid
5. Loop `claude remote-control --name <repo> --spawn worktree --permission-mode <mode>`; the pod is ready once it reports connected

**Config** (Helm values → config file): allowed repos (globs, empty = none), max sessions (5), image, volume size, resources, permission mode (`default`). Per-repo rules can override image, env, `envFrom` secrets, resources and GitHub token secret. The last one matters because a fine-grained token covers one owner, so `acme-labs` needs its own.

## Security

- The main agent holds only the berth token, with no Kubernetes rights. It chooses repo and branch, never pod specs
- berth gets a Role in its own namespace: StatefulSets, pods, logs, exec (for the unpushed-work check). No right to read Secrets, though it can start pods that mount them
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

GitHub App tokens, GitLab, idle cleanup, a web UI, and sending a first prompt
along with the start (Remote Control has no documented way to do it).
