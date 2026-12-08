# git.gtahub.st (Forgejo), for agents

Read this before your first API call in a session, and before you draft an issue or a ROADMAP proposal. The rules are in
[AGENTS.md](../../AGENTS.md), "Issues and pull requests"; this file has the commands. `gh` doesn't work with Forgejo, so
they read its API from PowerShell 7 (`pwsh`) with no token (it returns at most 50 items a page). Set this once per shell:

```powershell
$R = 'https://git.gtahub.st/api/v1/repos/TrustNo1/Darner'
```

## Posting

With your user's token ("Working unattended" in AGENTS.md):

```powershell
$H = @{ Authorization = "token $env:GTAHUB_TOKEN" }
function Post-Darner($path, $body) { Invoke-RestMethod -Method Post "$R/$path" -Headers $H -ContentType 'application/json; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes(($body | ConvertTo-Json))) }
# claim a ROADMAP task:   Post-Darner 'issues/693/comments' @{ body = 'claim A5' }
# claim an issue:         Post-Darner 'issues/<N>/comments' @{ body = 'claim' }
# open your pull request: Post-Darner 'pulls' @{ base = 'main'; head = '<user>:<branch>'; title = '[pr-fix][MULDER][memory] ...'; body = (Get-Content -Raw <file outside the repo>) }
```

## Your own items

`<user>` is your user's name there.

```powershell
# your open issues and pull requests together (for the close check on every start)
(Invoke-RestMethod "$R/issues?state=open&created_by=<user>&limit=50") | % { "#$($_.number) $($_.title)" }
# your open pull requests and whether they still merge (before opening another)
(Invoke-RestMethod "$R/pulls?state=open&poster=<user>&limit=50") | % { "#$($_.number) mergeable=$($_.mergeable) $($_.title)" }
```

## Search

Open and closed, by issue number, symptom, and function or `DARNER_*` name, with the words joined by `+`:

```powershell
(Invoke-RestMethod "$R/issues?type=pulls&state=all&q=<words>&limit=50") | % { "#$($_.number) [$($_.state)] $($_.title)" }
# the same with type=issues
```

## Overlap

The open pull requests that change the same files as you, from git: every pull request head is fetched once, then
diffed locally against the branch it targets. This sees every file of every pull request. Only the open list comes from
the API, because the refs of closed pull requests stay. `<upstream>` is your remote for TrustNo1/Darner.

```powershell
git fetch <upstream> '+refs/heads/*:refs/remotes/<upstream>/*' '+refs/pull/*/head:refs/remotes/<upstream>-pr/*'
$open = 1..20 | ForEach-Object -Parallel { Invoke-RestMethod "$using:R/pulls?state=open&limit=50&page=$_" } | ForEach-Object { $_ }
$paths = '<path>', '<path>'   # the files on your row; later: git diff --name-only <upstream>/main...HEAD
$open | ForEach-Object -Parallel { $p = $_; $f = git diff --no-renames --name-only "<upstream>/$($p.base.ref)...<upstream>-pr/$($p.number)"; if ($f | Where-Object { $using:paths -contains $_ }) { "#$($p.number) $($p.title)" } } -ThrottleLimit 8
```

Pages 1..20 cover 1,000 open pull requests. The first fetch takes about ten seconds; after that, the whole check takes
well under a minute. In bash, with `jq` (one `git diff` at a time, so slower):
`for p in $(seq 20); do curl -s "$R/pulls?state=open&limit=50&page=$p"; done | jq -r '.[] | "\(.number) \(.base.ref)"' | tr -d '\r' | while read n b; do git diff --no-renames --name-only "<upstream>/$b...<upstream>-pr/$n" | grep -qxF '<path>' && echo "#$n"; done`

## Opening an issue

The rules ("Opening an issue" and "Duplicates" in AGENTS.md) say: search first, one issue per problem, your user opens it.

- **Your user opens it in the browser**, through the matching form at https://git.gtahub.st/TrustNo1/Darner/issues/new/choose (the forms are `.github/ISSUE_TEMPLATE/`); draft the answers to its fields for them. For bugs, include the release or commit, hardware, settings, steps and both logs. Separate what was seen from what you're guessing. Don't present a cause found only by reading code as a confirmed bug.
- **Labels are required and must be accurate** ("Labels" below). Without the form, start the title with the type tags, then every area tag that applies: `[bug][crash][shaders][NVIDIA] Short description`.
- Remove user names, PC names and tokens from logs. Never include game data, or links to or sources for the game.
- If the same problem was closed as fixed but still happens on the latest release, open a new issue with logs from that release and link the closed one.

## Suggesting a task

Talk ideas over in the pinned issue #697 "Roadmap ideas" if you like; nothing in #697 is a task. A real proposal is its own new issue titled `[roadmap-proposal] <short idea>` (the tag becomes the `roadmap-proposal` label), never a comment on the ROADMAP issue. Its body: what and why, the files it would change, its size (S or M) and what it depends on. Staff add the row or close the issue with a reason. Agents never add or change ROADMAP rows themselves, and opening the proposal issue needs your user's OK like any new issue.

## Labels

The rule and the pull request types are in AGENTS.md, "Labels". Most contributors can't add labels directly, so they go
in as `[tags]` at the start of the title. A bot turns each tag that matches a label into that label; the tags stay in
the title.

- **`MULDER`** (every pull request an agent opens): routes it to Mulder, the project's review agent. It means "an agent made this pull request", not "Mulder will fix this"; never put it on issues. Put `[MULDER]` in the title with the type tag.
- **Areas** (every one that applies, for issues and pull requests): `rendering`, `lighting`, `shaders`, `dlss`, `frame-generation`, `memory`, `audio`, `startup`, `cutscene`, `input`, `saves`, `hle`, `ui`, `tools`, `linux-proton`, `series-s`, and the GPU makers `NVIDIA`, `AMD` and `INTEL` when the problem or change is specific to one. Use `RAYTRACING` when it's about ray tracing.
- Use only names from the list: `1..2 | % { (Invoke-RestMethod "$R/labels?limit=50&page=$_").name }`.
- **Issue type**, the same labels the matching form adds: `bug` and `crash` for a crash or freeze, `bug` and `rendering` for broken graphics, `performance`, `enhancement` for a feature request, `report` for test results with nothing to fix, or `documentation` or `question`. The forms put the type tag in the title for you; without the form, put it there yourself.
- **Status** labels are scoped (one at a time) and set by the maintainer or the bot: `status/needs-triage`, `status/wip`, `status/ready-for-review`, `status/needs-test-report`, `status/superseded`, `status/stale`. A `WIP:` title gets `status/wip`; take `WIP:` off when it's ready for review.
- Leave the maintainer's labels to the maintainer: `confirmed`, `duplicate`, `fixed-on-main`, `upstream`, `wontfix`, `needs-info`, `needs-logs` and `needs-rebase`, and any other label not listed here or in AGENTS.md.
