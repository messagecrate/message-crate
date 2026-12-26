# CI is the only gate

Every check that decides whether work may reach `main` runs in GitHub Actions.
A ruleset on `main` requires those checks to pass and requires a pull request to
carry them. The two scripts under `scripts/` decide nothing: `check-pr.sh` is a
fast pre-flight that catches the mistakes not worth a round trip, and
`check-all.sh` runs the whole set locally for anyone who wants it before
pushing, except, off Windows, the Windows-only cases of the server config
tests and the desktop app's local-server tests, and the secret scan when
gitleaks is not installed. No pull request builds the Docker image;
`nightly.yml` builds it from `main`.

`ci.yml` holds thirteen jobs on a ready pull request. On a draft, all of them
skip. A `changes` job diffs the branch against its base and publishes five
booleans — `rust`, `web`, `docs`, `server_config`, `local_server` — and the
heavy jobs read them:

| Job | Runs when | What it does |
| --- | --- | --- |
| `changes` | always, except on a draft | Diffs against the base and outputs `rust`, `web`, `docs`, `server_config`, `local_server` |
| `fmt` | `rust` | `cargo fmt --check` on the workspace and on `src-tauri` |
| `clippy` | `rust` | `cargo clippy --workspace --all-targets -- -D warnings`, then `cargo doc --workspace --no-deps --document-private-items` with `RUSTDOCFLAGS="-D warnings"`, so a broken intra-doc link fails (#3096) |
| `test` | `rust` | `cargo build --workspace` and `cargo test --workspace` |
| `check-tauri` | `rust` | `cargo check`, Clippy at `-D warnings`, rustdoc at `-D warnings` with private items, and `cargo test` on `src-tauri` |
| `windows-config` | `server_config` | `cargo test -p message-crate-server --lib "config::tests::"` on `windows-latest` |
| `windows-local-server` | `local_server` | `cargo test --manifest-path src-tauri/Cargo.toml --lib "local_server::"` on `windows-latest` |
| `web` | `web` | `biome ci`, `biome lint --error-on-warnings` on the timed-wait and Tauri-mock rules' canaries, `check-biome-restricted-imports.mjs`, `check-generated-api-types.sh`, `npm run build`, `npm test` |
| `docs` | `docs` | `npm ci`, `astro check`, `astro build` — the site without rustdoc or the HTTP API catalog |
| `license` | always | `check-license.sh` |
| `docker-context` ("Docker build context") | always | `check-docker-context.sh`: the Dockerfile's build context, and every `FROM` pinned by tag and digest |
| `secrets` | pull requests only | `check-secrets.sh`: gitleaks reads every commit the pull request adds, with the default rules plus `.gitleaks.toml`'s rule for `mc-user-` and `mc-api-` tokens and its allowlist of test vectors |
| `version` | always | `check-version-lockstep.sh`: the four product version files and their lockfiles agree, and on a `v*` tag agree with the tag; then `check-changelog.sh`: `CHANGELOG.md`'s width, tight lists and dated entries |

The ruleset requires eleven of them: every job but `docker-context` and
`windows-local-server`. Both run green on `main`, and each waits only for
the maintainer to add it to the ruleset by hand. `docker-context` was
required as "Docker rust-builder context" until its check was renamed to
"Docker build context" (#2999): the old name left the ruleset and the new
one is not in it yet (#2838). `windows-local-server` is to be required for
the reason the ruleset requires `windows-config` (#2788).
`secrets` has been required since 2026-10-24 (#3093).
GitHub's own secret scanning and push protection are on for the repository
as well. They block a provider token at `git push`, and the gitleaks job finds what
their patterns miss, such as a pasted Session or API token. The job runs on
pull requests only, so the release jobs do not need it:
a tag carries commits a pull request already scanned.

Three classifier arms are not what the directory alone would suggest.
`scripts/check-generated-api-types.sh` and the generator's own tree,
`scripts/openapi-typescript/`, set `web`, not `rust`, because the `web` job is
the one that runs them. Every other path under `scripts/` falls to `rust`.
`crates/server/server/src/config.rs` and everything under
`crates/server/server/src/config/` set `server_config` as well as `rust`, and
so does any change to a workflow. The `windows-config` job reads it. The
check that keeps the website directory and the Data Directory apart
(`Config::require_static_dir_apart`) has cases only Windows has: a junction's
target that comes back verbatim (`\\?\C:\...`), and a short name
(`WEBSIT~1`) that stands for a long one. Every other job that runs on a pull
request runs on Linux. A Windows build is not worth its time on a pull request
that cannot change these paths. The ruleset requires the job all the same
(#2788). When the job's `if:` skips it, GitHub counts the required check as
passed. So the job holds back only a pull request that changes the config
paths or a workflow. Any other pull request merges without a Windows build.
On a push, a tag or a manual run it runs like every other job, and the `docker` and
`release` jobs need it, so a release waits for it (#2683).
`src-tauri/src/local_server.rs` and everything under
`src-tauri/src/local_server/` set `local_server` as well as `rust`, and so
does any change to a workflow. The `windows-local-server` job reads it, and
skips and runs as `windows-config` does, but the ruleset does not require it
yet (above). Closing the desktop app ends the server it started and every
process that server started, such as ffmpeg converting a video. On Windows a
Job Object does that (`src-tauri/src/local_server/process_tree.rs`), and the
`check-tauri` job runs on Linux, where the process-group code runs instead.
The job's tests start a stand-in server in the Job Object with a child of
its own, then kill the server, or end it alone and close the job's handle,
and see both processes end (#1962). macOS runs the process-group code the
Linux tests cover. `Cargo.lock` does not set `local_server`, so a dependency
bump does not start a Windows build on a pull request. The push to `main`
runs the job.

`src-tauri`'s Clippy and rustdoc stay inside `check-tauri` rather than the
`clippy` job, because its build needs the webkit and gtk system packages that
job already installs; a second install would double the cost for no
coverage. The workspace's rustdoc is a step of `clippy` for the same reason:
it needs that job's packages, and its own job would install them and fill a
cache a second time.

The dependency audits live in `audit.yml`, not `ci.yml`. That workflow runs
`cargo deny check advisories`, `npm audit --audit-level=high` for `web/`,
for the API type generator in `scripts/openapi-typescript/` and for the
browser check of the served website in `scripts/website-check/`, and
`scripts/audit-docs.sh` for `docs/`, which fails on any high or critical
advisory except the ones it lists as having no patched version. It is
triggered by a pull request that touches a dependency manifest or lockfile
(`Cargo.toml`, `Cargo.lock`, and the `src-tauri`, `web/`, `docs/`,
`scripts/openapi-typescript/` and `scripts/website-check/` manifests and
lockfiles), the cargo-deny config
`deny.toml`, `audit.yml` itself or `scripts/audit-docs.sh`, by a weekly
schedule, and by hand.

Test coverage lives in `coverage.yml` for the same reason seen from the other
side: it is a report that never fails a pull request, so it has no place in a
workflow whose every job can fail one. It runs `scripts/coverage.sh`
(cargo-llvm-cov over the workspace) on each push
to `main` and on demand, and keeps the reports as a workflow artifact.
Mutation testing lives in `mutants.yml` for the same reason. It runs
`scripts/mutants.sh` (cargo-mutants over the workspace, less what
`.cargo/mutants.toml` leaves out) only when started by hand, split across
shards because a full run takes well over a day on one machine, and a missed
mutant never fails anything.

The nightly run lives in `nightly.yml` for the same reason. It builds the
release Dockerfile from `main` once a night and starts the image with
`scripts/check-docker-compose.sh` and `docker/compose.release.yml`. No pull
request builds the image, so the nightly run is where a change that breaks it
shows before a release; the `docker` job in `ci.yml` (a release, or a manual
run that pushes `sha-<commit>`) builds it and runs the same check before it
pushes (see the amendments of 2026-10-14 and 2026-10-24 below). A change
can break the image, or make the server write outside `/app/data` at start,
so that it no longer starts under the Compose files' read-only root
filesystem.
It then loads the website the image serves in a headless browser
(`scripts/check-served-website.sh`), logs in to the Demo Account, searches
and opens a conversation, and fails on a console error or a 5xx: the web
app's tests mock the server and the server's tests never load the website,
so nothing else runs the two together.
A second job runs on GitHub's Windows on ARM runner (`windows-11-arm`). The
desktop app gives Windows on ARM the Windows x64 ffmpeg and ffprobe, which
Windows runs under emulation, and nothing else runs them there.
`scripts/check-windows-arm-ffmpeg.sh` downloads exactly the files
`src-tauri/src/tool_downloads/pins.rs` pins for that platform, checks their
pinned SHA-256 as the app does, asks ffprobe about a committed video and
converts it with ffmpeg the way the Media Stage does, to H.264 for Convert
media and to HEVC for Convert & Compress media (#2370). The workflow gates
nothing: it has no pull request trigger and is not in the ruleset's required
list. A scheduled run does nothing when `main` is still at the commit the
previous scheduled run saw. Its verdict arrives after the merge, so it reports
by opening an issue labeled `bug`, or by commenting on that issue while it is
open, rather than by a check on a pull request.

The docs build on a pull request is the `docs` job in `ci.yml`, not a trigger
on `docs.yml` — a required check that lives in a path-filtered workflow
deadlocks every pull request that misses the filter, exactly like
`paths-ignore`. `docs.yml` keeps the full build with rustdoc and the Pages
deploy, and runs on the `v*` tag that ships a release, or by hand.

The site publishes on a release, not on a merge. messagecrate.app describes the
product people can install, and between releases that is the tagged version,
not the tip of `main`; a page that documents a screen nobody can download yet
is wrong for every reader who arrives from the download link. Publishing on
merge also did real work for nothing: a burst of twelve squash merges on
2026-09-05 produced twelve Pages runs, eleven of them canceled by the next,
each after a full `cargo doc`. `workflow_dispatch` stays for a docs-only
correction that should not wait for the next tag.

On a `v*` tag the `docker` and `release` jobs depend on every job in `ci.yml`,
and `github-release` depends on both of them, because its notes promise the
Docker image as well as the installers. Nothing ships unless everything is
green.
A CI run started by hand can push the image as `sha-<commit>` after the same
jobs, and never a release, whatever ref it names.

The `release` matrix installs `tauri-cli` with `cargo binstall`, not
`cargo install`. `tauri-cli` publishes cargo-binstall metadata pointing at
prebuilt `cargo-tauri-{target}` archives on its GitHub releases, so the
install is a download. Compiling it from source took 5.6 minutes on Linux, 8.5
on macOS and 10.6 on Windows in the v0.8.3 release, about as long as building
the app itself. The `^2` version range stays, so the release remains on the
major the desktop app targets. The step passes `--strategies crate-meta-data`,
which drops binstall's compile fallback, so a missing archive fails the step
rather than quietly costing the ten minutes again. The macOS leg adds
`--pkg-fmt zip`: `tauri-cli`'s metadata declares `tgz` and overrides only
`x86_64-apple-darwin` to `zip`, while its release ships only a `zip` for
`aarch64-apple-darwin`, the runner's target. A dry run of binstall 1.23.0
against that target fails without the flag and resolves 2.11.4 with it. The
step also passes the workflow's `GITHUB_TOKEN`: binstall resolves the asset
through api.github.com, and unauthenticated requests share GitHub's
sixty-per-hour limit with every other runner on the same address, which is a
403 in practice. A dry run on the runners without the token failed on Linux
and macOS and passed on Windows by luck of the address.

## Why

`scripts/check-pr.sh` began as a stopgap: a way to see whether a branch was
ready for a pull request by checking formatting and the other cheap things.
It grew by accretion. Every time a check appeared in CI, someone added it
locally as well, and every time a check seemed useful locally, it stayed out of
CI because CI already took long enough. By the time this decision was written
the script ran a full workspace build and test, `cargo deny`, two `npm audit`
invocations, the web bundle build, and the documentation site check and build —
serially, in one shell, on one machine.

That is the same work GitHub Actions performs across ten parallel runners. The
script therefore cost roughly ten times the wall-clock of a `git push` and
returned the same answer. A pre-flight that takes as long as the real flight is
not a pre-flight.

The accretion also ran the other way, and left four holes.

**Clippy gated nothing.** `AGENTS.md` said "CI does not run Clippy" in three
separate places. The only Clippy that failed anything was the `src-tauri`
invocation inside the `check-tauri` job, which has run at `-D warnings` for
some time and is clean. The workspace carried seventeen warnings: two unused
`empty_contacts` imports in the exporter smoke tests, an unused `tmp` binding,
two needless `mut`, two needless borrows in
`crates/exporters/imessage-ir-exporter/src/attachments.rs`, an empty line after
a doc comment, items declared after a test module, an `if let` that is
`.unwrap_or_default()`, three `too_many_arguments` — including a nine-argument
function at `crates/libs/push/src/run.rs:2055` — three `type_complexity`,
and a `contains` method at
`crates/exporters/imessage-ir-exporter/src/contacts.rs:71` that nothing calls.

**A documentation pull request was checked nowhere.** `ci.yml` carried
`paths-ignore: docs/**`, and `docs.yml` had no `pull_request` trigger. A
pull request touching only `docs/` triggered no workflow at all, so a broken
`astro check` merged green and then failed on `main`, where the same workflow
both builds and deploys. The site stopped updating until someone fixed it
forward.

**Two checks existed only on a developer's machine.**
`scripts/check-generated-api-types.sh` regenerates
`web/src/lib/serverApi.types.ts` from `docs/src/assets/openapi.json` and diffs
the result; it is the only thing tying the generated TypeScript to the
specification, and no CI job ran it. `vite build` ran only in the tag-only
`release` job, so a bundle that TypeScript accepted and Vite rejected surfaced
during a release build, where the fix has to be a new tag. A third gap sat
between them: CI type-checked with a bare `npx tsc --noEmit`, which reads
`tsconfig.json` alone, while `web/package.json`'s `typecheck` script also reads
`tsconfig.test.json`. Test files were type-checked locally and not in CI.

**A release did not depend on its own checks.** The `docker` and `release` jobs
declared `needs: [fmt, test, test-postgres, check-tauri]` — four of the ten jobs
that run on a tag. A failing `web-test` did not stop the Docker image, the
desktop installers, or the GitHub Release, and the desktop installers bundle
`web/`. The web app could ship with red tests.

Behind all four sat a fifth fact: `main` had neither a ruleset nor classic
branch protection. Nothing in CI was required, so a red pull request merged and
a direct push to `main` succeeded.

## Considered and rejected: making `check-pr.sh` mirror CI exactly

The tidiest-sounding resolution is to define `check-pr.sh` as precisely what CI
runs, so that a green script guarantees a green pull request. It fails on
arithmetic. CI's value comes from running ten jobs at once on ten machines; a
shell script runs them one after another on one. Mirroring converts a
five-minute parallel result into a twenty-minute serial one, and the reward is
information that a push produces for free. The mirror is also fragile in the
one direction that matters: it has to be updated every time CI changes, and
nothing enforces that it was.

## Considered and rejected: deleting the heavy local script

Cutting `check-pr.sh` down to format and lint suggests deleting the expensive
work outright and letting CI own it. That removes a real convenience. Running
the full set by hand means assembling `cargo test --workspace`, the `src-tauri`
invocation with its `--manifest-path`, two `npm` trees, and four helper
scripts. Keeping one command that runs everything costs a file; making somebody
retype nine commands costs them every time. Hence `check-all.sh`, which calls
`check-pr.sh` first and then does the rest.

`scripts/lint-all.sh` was deleted instead. Its contents — Clippy on both
manifests plus the web linter — became a strict subset of the new
`check-pr.sh`, and a third script that is a subset of the first is how the
original drift started.

## Considered and rejected: auditing dependencies on every pull request

`cargo deny` and `npm audit` read a remote advisory database. They fail when
somebody publishes an advisory, not when somebody writes bad code, so on every
pull request they turn unrelated work red and hold it hostage to a dependency
bump. `deny.toml` already carries six ignored advisories, which is the
maintenance tail of exactly that pressure.

Removing them entirely was also rejected. A Dependabot pull request is the one
case where an audit result should change the merge decision, and it is
identifiable: it changes a lockfile. GitHub applies path filters at the
workflow level rather than the job level, so scoping the audits to lockfiles
required moving them into `audit.yml`. The weekly schedule covers newly
published advisories within seven days without ambushing a feature branch.

The cost of that split is that `needs:` cannot name a job in another workflow,
so the release jobs cannot depend on the audits. Running the audits on the tag
anyway was rejected as worse than not running them: they would report after the
release had already been created, which reads like a gate and is not one. A tag
is cut from a `main` that the schedule audited within the last week.

## Considered and rejected: path filters on the workflow trigger

`paths-ignore` on `on.pull_request` is the cheapest way to skip irrelevant
work, and it is incompatible with required status checks. A job skipped by an
`if:` condition reports success; a workflow that never starts reports nothing at
all, and GitHub holds the pull request pending forever waiting for a check that
will never arrive. Since the ruleset is the point — the previous eight
paragraphs are only advice without it — the path logic moved inside the
workflow, into the `changes` job.

## Consequences

A draft pull request's run of `ci.yml` skips every job. `changes` skips on a
draft, and every other job needs it, so they skip too. Marking the pull
request ready starts a run that does the work.
Pushes before a review, and a review's own pushes before its last one, were
building heads that the next push replaced, so they now cost no runners.
The price: a skipped job counts as passed, so a draft's required checks read
green while nothing ran. They mean nothing until the pull request is ready,
and `pr-review` watches the run started by marking it ready rather than the
check list (AGENTS.md, "Review on the pull request", step 6). GitHub does not
merge a draft, so a green draft cannot merge.

`check-pr.sh` checks rather than rewrites. It no longer calls `format-all.sh`,
so it can now fail on formatting, which it never could before. `format-all.sh`
is the thing to run when it does.

Turning the Clippy gate on requires the seventeen warnings to be fixed first,
in their own change, or `main` goes red on the merge that adds the job. The
three `too_many_arguments` and three `type_complexity` warnings are fixed at the
call site rather than silenced workspace-wide in `[workspace.lints]`: a blanket
allow is permanent and invisible, and the next nine-argument function would
inherit it. A specific site that genuinely wants nine arguments carries a local
`#[allow]` with a reason.

The `test-postgres` job is gone. For a while its Postgres service sat on the
`test` job, which ran the server suite a second time on Postgres. Postgres
support was then removed (`0017-sqlite-is-the-only-database-engine.md`), so
the `test` job runs `cargo test --workspace` once.

The job also installs ffmpeg. The transcode, media and demo-seed tests check
for it and return early when it is missing, and for a while no runner had it,
so twenty-six tests, the crash-recovery and resume suite among them, passed
on every pull request without running. A test that skips itself is not a
gate, so the tool it needs is part of the job.

A pull request's own run checks it against the `main` it branched from, not
the `main` it lands on, so two pull requests that are green on their own can
squash-merge into a `main` that does not compile. The ruleset required the
merge queue for a time (#1514), which ran `ci.yml` again on each pull request
merged onto the latest `main`, and no longer does (#1548): a pull request
merges directly once its own checks are green. The queue made every merge
wait for a second CI run after its own checks were already green: its 11
successful runs on 2026-10-03 took up to 8 minutes each, 4 at the median. On
2026-10-02, the day before the queue, 179 pull requests merged to `main`; at
that rate the wait held up more work than fixing the rare red `main` it
prevents. The run on the
push to `main` is where such a break shows, and it is fixed forward: a pull
request whose review finds `main` red on the same job stops and says so
(AGENTS.md, "Review on the pull request", step 6).

`ci.yml` cancels an in-progress run only for a `pull_request` event, never for
a push to `main` or a tag, so a run on `main` that has started keeps its
verdict. Before this, a burst of squash merges canceled every `main` run but
the last. Twelve merges on 2026-09-05 left eleven canceled runs and one
result.

GitHub still keeps only one waiting run per concurrency group, so a merge that
lands while one `main` run works and another waits cancels the one that waits.
Twelve merges that all land while the first run works now leave two results,
the first run and the last, and cancel the ten between them. A run started by
hand has a group of its own, so no merge cancels a manual run that is meant to
push the Docker image (#1555).

The ruleset also requires every review conversation to be resolved before a
merge. It requires no approving review. When this was decided, the agent that
opened a pull request used the same account as the one that reviewed it, and
GitHub does not let the author of a pull request approve it. Reviews are now
posted by the `message-crate-reviewer` app, which could approve, and still no
approval is required. The review is the conversations: the
reviewer leaves each finding as a comment on the line, the author answers it
with the commit that fixes it or the reason it stays, and resolves it. A pull
request with an open finding cannot merge. Approvals from a second
account or a paid review bot would add a cost and no check that the
conversations do not already make.

The `pr-review` skill (`.claude/skills/pr-review/`) is that review. Three
sub-agents read the diff with fresh context, one each for the repo's
standards, the issue it implements, and correctness, so one axis cannot mask
another. Every finding is posted, judgment calls included, and closes as
fixed, declined with evidence, or deferred to a filed issue, so nothing the
review raised is dropped without a record. The fix commits get one more
Standards and Correctness pass. Its comments carry a `<!-- pr-review -->`
marker, and only the user resolves a thread without it. A pull request the
skill has taken through all of that, with green checks, is merged without
asking the user. The review is the check a merge used to wait on them for.

The skill posts as the `message-crate-reviewer` GitHub App, through
`scripts/gh-as-reviewer.sh`, not as the user's account. GitHub allows one
account about 80 content-creating requests a minute and 500 an hour, and one
review posts 20 to 40 times: the review, a reply to each finding, the
re-review and the summary. With every session on the user's account, a busy
hour of reviews used up that limit, and every session's posts were refused
until it reset. The app has a limit of its own. A second account would too,
but the app needs no seat and its key opens only the repository permissions
it was given. It has write access to the code because GitHub lets an app
resolve a review thread with nothing less. It never pushes.

The `changes` job is load-bearing and worth testing before the ruleset is
enabled. A diff that is too broad runs the Rust matrix on a README edit; a diff
that is too narrow skips it on a code change. On a push, a tag or
a `workflow_dispatch` there is no base commit to diff against, so every output
is `true`.

`ci.yml` granted `contents: write` and `packages: write` to every job. Only
`github-release` writes anything with the GitHub token, and the Docker image
goes to Docker Hub under its own secret rather than to GitHub Packages. The
workflow now grants `contents: read`, and `github-release` alone asks for
`contents: write`. `docker` and `github-release` also ask for
`id-token: write` and `attestations: write`, and nothing more, because each
writes a build provenance attestation for what it publishes (#2096).

`docs.yml` took two corrections while the pull-request docs build moved into
`ci.yml`. Its concurrency group was a bare `pages` with
`cancel-in-progress: true`, which let any other run in that group cancel a
production deploy; it is now scoped by `github.ref`. Its `pages: write` and
`id-token: write` permissions sat at workflow level; they now sit on the
`deploy` job alone. The pull-request docs build skips rustdoc, because
copying prebuilt rustdoc HTML into `public/` cannot change whether Astro
builds, and `cargo doc` failures are compile failures that the `test` job
already catches. It skips the HTTP API catalog copy for the same reason:
`docs/scripts/copy-http-api-reference.sh` writes into `public/`, which
`astro check` never reads, and `astro.config.mjs` excludes
`/docs/developer/rustdoc/**` from link checking, so the step changed nothing
the job verified. `docs.yml` still runs both before the build it deploys.

Every sentence in `AGENTS.md` and `CLAUDE.md` describing the old arrangement is
now false and was rewritten — in particular the three statements that CI does
not run Clippy, and the descriptions of `check-pr.sh` and the deleted
`lint-all.sh`.

## Amended 2026-10-14: the Docker image is checked nightly, not per pull request

`ci.yml` had a `docker-build` job ("Docker image builds") that built the
release image and started it with `check-docker-compose.sh` on every pull
request that changed the Dockerfile, a Cargo manifest, the lockfile or the
toolchain pin. It was added because the image used to be built for the first
time on the release tag, so a pull request that broke `docker/Dockerfile`
merged green and the release failed. It took 8.5 to 11 minutes a run and was
a required check, so a dependency pull request that changed only the lockfile
paid it too.

It is gone (#2904). `nightly.yml` builds the same image from `main` every
night `main` changed, runs the same Compose check and the website check, and
opens a `bug` issue when it fails. The release's `docker` job builds the image
before it pushes it, so an image that does not build fails the release rather
than shipping. That job does not start the image, so an image that builds but
fails the Compose check is caught only by the nightly run; a tag pushed before
that run can ship it (#3000). A broken Dockerfile can now reach `main`, and
shows within a day; the fix is a commit, not a new tag. The nightly run stays
a report, not a gate.

The `docker-context` job stays on every pull request: it takes seconds. It
was named "Docker rust-builder context", but `check-docker-context.sh` also
fails any `FROM` in `docker/Dockerfile` that is not pinned by tag and digest,
so it is now named "Docker build context" (#2664).

## Amended 2026-10-24: the `docker` job starts the image before it pushes

The gap the 2026-10-14 amendment left is closed (#3000). The `docker` job (a
release, or a manual run that pushes `sha-<commit>`) builds the image, loads
it into the runner's Docker and starts it with `check-docker-compose.sh`,
without `--website`. A second build step on the same builder then pushes it,
served from the cache the first step wrote. An image that builds but fails the
Compose check now fails the job, and nothing is pushed, even when a tag comes
before that night's run. The nightly run is still the only one that loads the
website in a browser.
