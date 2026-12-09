# Runbook: Version Release

## Overview

Release a new version of `cscf` from [AWS-Continuum/continuum-supply-chain-firewall](https://github.com/AWS-Continuum/continuum-supply-chain-firewall) to npm, PyPI, crates.io and RubyGems, and as a GitHub Release. An agent follows the steps in order. It bumps the version in a pull request, tags the merge commit, starts `release.yml` from the tag, watches the publish chain, and checks what each registry and the GitHub Release serve.

Written against `main` at `42764ca` (2026-12-09), after PR #43 added the GitHub Release to `release.yml`. If a workflow named here has changed since, re-check the step that uses it before you run it.

### How a release works today

| Item | Today | Source |
| --- | --- | --- |
| Version | `Cargo.toml` holds it. `Cargo.lock` repeats it. Every packaging script and workflow reads it from `Cargo.toml`. | `scripts/package-common.sh`, `release.yml` |
| Start | `release.yml` runs on `workflow_dispatch` only. Pushing a tag doesn't start it. | `release.yml` `on:` |
| Publish gate | `release-version` runs only when the run's ref starts with `refs/tags/v`. It fails unless the tag is `v` plus the `Cargo.toml` version. Every publish job depends on it. A run from a branch builds and packages, and publishes nothing. | `release.yml` `release-version` |
| Release guard | `release-version` also fails when `gh release view` finds a GitHub release for the tag. `github-release.yml` checks again before it packages and creates the release. | `release.yml` `release-version`, `github-release.yml` |
| Publish order | `publish-pypi`, then `publish-npm`, then `publish-crates`, then `publish-rubygems`, then `publish-github`. Each needs the one before it. `publish-github` calls `github-release.yml`, which creates the GitHub Release. | `release.yml` `needs:` |
| Approval | Each publish job uses an environment: `pypi`, `npm`, `crates`, `rubygems` and `github-release`. Each waits for a required reviewer. | GitHub environments |
| Credentials | Trusted publishing over OIDC. No registry token is stored. `publish-github` uses the run's `GITHUB_TOKEN` with `contents: write`, `actions: read`, `id-token: write` and `attestations: write`. | `release.yml` |
| Artifacts | 1 npm tarball, 8 wheels, 1 crate, 6 gems. The GitHub Release gets 6 archives, `cscf-<version>-<target>.tar.gz` or `.zip` for the 2 Windows targets, plus `SHA256SUMS`, with build provenance for each archive. | 1.0.1 release run, `scripts/package-release.sh` |

### Human gates

`AGENTS.md` says not to create releases or tags, or publish packages, without explicit user direction. Each gate below is a point where the agent stops for that direction.

| Gate | Who acts | What can't be undone |
| --- | --- | --- |
| Push `release-<new_version>`, open the pull request, and start the branch run and the `published.yml` run (Steps 7, 8 and 16) | The agent. Choosing mode `release` is the go-ahead. | Nothing. None of these publishes. |
| Approve and merge the version pull request | A human reviewer who isn't the author. The agent merges only on an explicit go-ahead. | Nothing yet. A merge can be reverted. |
| Push tag `v<new_version>` | The agent, after an explicit go-ahead | Nothing yet. No ruleset protects `v*` tags. The tag can still be deleted, but it must stay once any registry has the version. |
| Start `release.yml` from the tag | The agent, after an explicit go-ahead | Nothing yet. Nothing publishes until a reviewer approves an environment. |
| Approve `pypi`, `npm`, `crates`, `rubygems` | The environment's required reviewers. Never the agent. | Each approval publishes. A published version can't be reused on that registry. |
| Approve `github-release` | The environment's required reviewers, as Steps 2 and 14 read them from the API. The operator can be one of them. Never the agent. | The approval creates the GitHub Release with its archives and records their build provenance in Sigstore's public transparency log. A maintainer can delete the release. The log entries stay. |

### Rules for every step

- You MUST run each shell block as one `bash` script that starts with the preamble from Step 1, because every block reads `V`, `R` and the state file from it.
- You MUST treat a block's exit code as its result: `0` passes, and `3` means not finished (wait, then run it again) only when the block printed a `WAIT` line. Any other code fails unless the step's constraints say otherwise.
- You MUST treat an explicit go-ahead (the merge, the tag push, the dispatch from the tag) as covering one run of the block it was given for. After a restart, You MUST show the `READY` line or the pull request again and ask again, because the state may have changed since the go-ahead. Choosing mode `release` stays the go-ahead for Steps 7, 8 and 16 after a restart. Those blocks read the state file and don't repeat an action that already happened.
- You MUST NOT approve an environment deployment by API, CLI or web page, even when your token is allowed to, because the reviewer's approval is the human check on what gets published.
- You MUST NOT publish from a local machine (`cargo publish` without `--dry-run`, `npm publish`, `twine upload`, `gem push`, `gh release create`) because published builds must come from the release workflow, and a published version can't be reused.
- You MUST NOT rerun, cancel or start a workflow run unless a step tells you to, because a run from a release tag can publish.
- You MUST NOT change repository settings, rulesets, environments, secrets or variables since those are the maintainers' decisions.
- You MUST stop and report when a block's output doesn't match what its step expects, because every step assumes today's workflows and settings.

## Parameters

- **new_version** (required): The version to release, as `X.Y.Z` with no leading `v` and no pre-release suffix, for example `1.0.2`. It must be higher than the version in `Cargo.toml` on `origin/main`, and no registry may have it.
- **mode** (optional, default: "release"): `release` runs every step. `dry-run` runs Steps 1 to 7 on a detached `HEAD`, leaves the bump uncommitted, and stops before any commit, push, pull request, dispatch or tag.
- **repo_dir** (optional, default: the absolute path of the current directory): Absolute path to a clone whose `origin` is `https://github.com/AWS-Continuum/continuum-supply-chain-firewall`, with a clean working tree. Each block runs as a new script, and a relative path would depend on where each one starts. For a dry run, use a fresh detached worktree.
- **state_dir** (optional, default: "$HOME/.local/state/cscf-release"): Directory outside `repo_dir` for the state file `v<new_version>-<mode>.json`. A dry run and a release of the same version keep separate state files.

**Constraints for parameter acquisition:**
- If all required parameters are already provided, You MUST proceed to the Steps
- If any required parameters are missing, You MUST ask for them before proceeding
- When asking for parameters, You MUST request all parameters in a single prompt
- When asking for parameters, You MUST use the exact parameter names as defined
- You MUST NOT pick new_version yourself from the tags or the registries, because choosing the next version is a release decision.
- You MUST confirm mode with the operator before Step 1 when they didn't name it, because the default publishes.

## Steps

### 1. Start or resume the release record

Check the parameters and tools, then create or load the state file. Every later block starts with this preamble. Fill in the four values once and reuse it unchanged. Run the second block below with the preamble in front of it, like every later block.

```bash
set -euo pipefail
V="<new_version>" MODE="<mode>" REPO_DIR="<repo_dir>" STATE_DIR="<state_dir>"
R=AWS-Continuum/continuum-supply-chain-firewall
S="$STATE_DIR/v$V-$MODE.json"
export PATH="$HOME/.cargo/bin:$PATH"
cd "$REPO_DIR"
state() { jq -r --arg k "$1" '.[$k] // empty' "$S"; }
set_state() { jq --arg k "$1" --arg v "$2" '.[$k] = $v' "$S" >"$S.tmp" && mv "$S.tmp" "$S"; }
```

```bash
[[ "$V" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] || { echo "FAIL: new_version '$V' is not X.Y.Z"; exit 1; }
case "$MODE" in release | dry-run) ;; *) echo "FAIL: mode '$MODE' is not release or dry-run"; exit 1 ;; esac
for tool in git gh jq curl python3 cargo; do
  command -v "$tool" >/dev/null || { echo "FAIL: $tool is not on PATH"; exit 1; }
done
if [ "$MODE" = release ]; then
  for tool in npm uvx; do
    command -v "$tool" >/dev/null || { echo "FAIL: $tool is not on PATH (Step 17 needs it)"; exit 1; }
  done
  command -v sha256sum >/dev/null || command -v shasum >/dev/null || { echo "FAIL: neither sha256sum nor shasum is on PATH (Step 17 needs one)"; exit 1; }
  ghv=$(gh --version | sed -n 's/^gh version \([0-9][0-9.]*\).*/\1/p')
  python3 -c 'import sys; sys.exit(tuple(map(int, sys.argv[1].split("."))) < (2, 66, 0))' "$ghv" 2>/dev/null \
    || { echo "FAIL: gh ${ghv:-of unknown version} is older than 2.66.0 (Step 17's gh attestation verify needs 2.66.0 or later)"; exit 1; }
fi
echo "ruby: $(ruby --version 2>&1 | head -n 1) (Step 17's gem install needs 2.7 or later)"
git remote get-url origin | grep -qiE "github\.com[:/]$R(\.git)?$" || { echo "FAIL: origin is not github.com/$R"; exit 1; }
gh auth status >/dev/null 2>&1 || { echo "FAIL: gh is not logged in"; exit 1; }
mkdir -p "$STATE_DIR"
case "$(cd "$STATE_DIR" && pwd -P)/" in "$(pwd -P)"/*) echo "FAIL: state_dir is inside repo_dir"; exit 1 ;; esac
if [ -f "$S" ]; then
  echo "RESUME: $S"; jq . "$S"
  [ "$(state mode)" = "$MODE" ] || { echo "FAIL: $S was started in mode $(state mode)"; exit 1; }
else
  jq -n --arg v "$V" --arg m "$MODE" --arg t "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
    '{version: $v, mode: $m, started: $t, last_step: "1"}' >"$S"
  echo "NEW: $S"
fi
```

**Constraints:**
- You MUST replace `<new_version>`, `<mode>`, `<repo_dir>` and `<state_dir>` in the preamble with the parameter values, and You MUST NOT edit the rest of it, because later blocks depend on its names.
- You MUST hard stop on any `FAIL` line and report it.
- If the block reports gh older than 2.66.0, You MUST ask the operator to update gh, and You MUST NOT update it yourself, because the check must not change the operator's machine. gh 2.59.0 crashed with a nil pointer error on `gh attestation verify` on 2026-12-09, because GitHub now serves attestation bundles by URL.
- If the block prints `RESUME`, You MUST continue at the step after `last_step`, because the steps that start runs or push refs check the state file and won't repeat their action.
- If the block prints `RESUME` in `dry-run` mode with `last_step` "7", You MUST report that the dry run is complete and stop, because dry-run mode has no steps after 7.
- You MUST NOT delete or edit the state file by hand, because it is the only record of run IDs after a restart.

### 2. Check GitHub access, environments and rules

Read the operator's permissions, the five environments and the rules on `main` and on release tags.

```bash
perm=$(gh api "repos/$R" --jq .permissions); echo "permissions: $perm"
[ "$(jq -r .push <<<"$perm")" = true ] || { echo "FAIL: the operator can't push to $R"; exit 1; }
me=$(gh api user --jq .login); set_state operator "$me"; echo "operator: $me"
envs=$(gh api "repos/$R/environments"); fail=0; mine=""
for e in pypi npm crates rubygems github-release; do
  who=$(jq -r --arg e "$e" '[.environments[] | select(.name == $e) | .protection_rules[] | select(.type == "required_reviewers") | .reviewers[] | (.reviewer.login // .reviewer.slug)] | join(",")' <<<"$envs")
  policy=$(jq -r --arg e "$e" '.environments[] | select(.name == $e) | if .deployment_branch_policy then "restricted" else "any ref" end' <<<"$envs")
  if [ -z "$who" ]; then echo "FAIL: environment $e is missing or has no required reviewer"; fail=1
  else echo "environment $e: reviewers $who; deploys from $policy"; fi
  case ",$who," in *",$me,"*) mine="$mine $e" ;; esac
done
echo "environments that list the operator as a reviewer:${mine:- none}"
echo "admins can bypass: $(jq -r '[.environments[] | select(.can_admins_bypass) | .name] | join(",")' <<<"$envs")"
echo "classic protection on main: $(gh api "repos/$R/branches/main" --jq .protection.enabled)"
rules=$(gh api "repos/$R/rules/branches/main" --jq '[.[].type] | unique | join(",")'); echo "rules on main: $rules"
case ",$rules," in *,pull_request,*) echo "main requires a reviewed pull request: yes" ;; *) echo "main requires a reviewed pull request: NO" ;; esac
case ",$rules," in *,required_status_checks,*) echo "main requires status checks: yes" ;; *) echo "main requires status checks: NO" ;; esac
for id in $(gh api "repos/$R/rulesets" --jq '.[] | select(.target == "tag") | .id'); do
  gh api "repos/$R/rulesets/$id" --jq '{name, include: .conditions.ref_name.include, exclude: .conditions.ref_name.exclude}'
done | jq -s . | python3 -c '
import fnmatch, json, sys
ref = sys.argv[1]
hits = [r["name"] for r in json.load(sys.stdin)
        if any(p == "~ALL" or fnmatch.fnmatchcase(ref, p) for p in r["include"])
        and not any(fnmatch.fnmatchcase(ref, p) for p in r["exclude"])]
print("tag rulesets covering " + ref + ": " + (", ".join(hits) or "none"))' "refs/tags/v$V"
[ "$fail" = 0 ] && set_state last_step 2
exit "$fail"
```

**Constraints:**
- You MUST hard stop when the block exits 1 and report the `FAIL` lines.
- You MUST report the reviewer list for each environment as the block prints it, because reviewers change and the operator needs to know whom to ask in Step 14.
- If the output says `main requires a reviewed pull request: NO`, You MUST treat Step 10's review as required anyway, because nothing else stops an unreviewed merge.
- If a tag ruleset covers `refs/tags/v<new_version>`, You MUST tell the operator before Step 12, because the tag push may be refused.
- If the operator is an environment reviewer or a repository admin, You MUST still follow the rule against approving deployments, because the token's ability to approve isn't permission to.

### 3. Check that main is green

Check the `push` runs on the head commit of `main`. Step 11 reuses this block for the merge commit by setting `CHECK_SHA`. With `CHECK_SHA` set, the block also waits for `e2e`, `e2e-linux` and `3pverification` runs, because the version bump changes code. On other commits, `e2e` and `e2e-linux` skip pushes that change only docs. A run on `main` can be cancelled when newer commits reach `main` before it starts or finishes. The block accepts a cancelled run when the same workflow later passed on a descendant commit of `main`. It ignores runs that a tag push started on the same commit.

```bash
SHA="${CHECK_SHA:-$(gh api "repos/$R/commits/main" --jq .sha)}"; echo "commit: $SHA"
runs=$(gh api "repos/$R/actions/runs?head_sha=$SHA&event=push&branch=main&per_page=100" --jq '[.workflow_runs[] | {id, name, path, status, conclusion, url: .html_url}]')
jq -r '.[] | "\(.name)\t\(.status)\t\(.conclusion // "-")\t\(.url)"' <<<"$runs" | sort
need="ci licenses"; [ -z "${CHECK_SHA:-}" ] || need="ci licenses e2e e2e-linux 3pverification"
for w in $need; do
  jq -e --arg w "$w" 'any(.[]; .name == $w)' <<<"$runs" >/dev/null || { echo "WAIT: no $w run yet"; exit 3; }
done
if jq -e 'any(.[]; .status != "completed")' <<<"$runs" >/dev/null; then echo "WAIT: runs in progress"; exit 3; fi
for p in $(jq -r '.[] | select(.conclusion == "cancelled") | .path' <<<"$runs"); do
  busy=$(gh api "repos/$R/actions/runs?branch=main&event=push&per_page=50" | jq --arg p "$p" '[.workflow_runs[] | select(.path == $p and .status != "completed")] | length')
  [ "$busy" = 0 ] || { echo "WAIT: $p was cancelled on $SHA and a later $p run on main is still in progress"; exit 3; }
  later=$(gh api "repos/$R/actions/runs?branch=main&event=push&status=success&per_page=50" | jq -r --arg p "$p" '[.workflow_runs[] | select(.path == $p)][0].head_sha // empty')
  git fetch -q origin main
  if [ -n "$later" ] && git merge-base --is-ancestor "$SHA" "$later"; then
    echo "SUPERSEDED: $p was cancelled on $SHA and passed on later main commit $later"
    runs=$(jq --arg p "$p" 'map(if .path == $p and .conclusion == "cancelled" then .conclusion = "superseded" else . end)' <<<"$runs")
  fi
done
if jq -e 'any(.[]; .conclusion != "success" and .conclusion != "superseded")' <<<"$runs" >/dev/null; then
  echo "FAIL: on $SHA:"
  for id in $(jq -r '.[] | select(.conclusion != "success" and .conclusion != "superseded") | .id' <<<"$runs"); do
    jq -r --argjson id "$id" '.[] | select(.id == $id) | "  \(.name) \(.conclusion)\t\(.url)"' <<<"$runs"
    gh api "repos/$R/actions/runs/$id/jobs?per_page=100" --jq '.jobs[] | select(.conclusion == "failure") | "    \(.name)\t\(.html_url)"'
  done
  exit 1
fi
echo "PASS: every push run on $SHA succeeded"
[ -n "${CHECK_SHA:-}" ] || set_state last_step 3
```

**Constraints:**
- If the block exits 3, You MUST wait 5 minutes and run it again, up to 18 times (90 minutes), then report that CI hasn't finished. `3pverification` alone took 65 minutes on `main` on 2026-12-07.
- If the block exits 1 in `release` mode, You MUST hard stop and report the failed job names and links.
- To decide whether a failed job matches [SLES package installs fail](#sles-package-installs-fail), You MUST read its log with the job-logs API given in that entry, because `gh run view --log-failed` printed nothing for these jobs with gh 2.59.0.
- If the block exits 1 in `dry-run` mode, You MAY continue to Step 4 after reporting the failure, because a dry run publishes nothing.
- You MUST NOT rerun failed jobs on `main` yourself, because a rerun is a write the operator hasn't approved and the failure may be real. If every failed job matches [SLES package installs fail](#sles-package-installs-fail), You SHOULD ask the operator to rerun the failed jobs, then run this block again.

### 4. Check that the version is unused

A published version can't be reused, and a tag or release with the same name would collide. Run both blocks. Both must pass.

```bash
git fetch -q origin main --tags
cur=$(git show origin/main:Cargo.toml | sed -n 's/^version = "\(.*\)"$/\1/p' | head -n 1); echo "Cargo.toml on origin/main: $cur"
python3 -c 'import sys; a, b = (tuple(map(int, x.split("."))) for x in sys.argv[1:]); sys.exit(a <= b)' "$V" "$cur" \
  || { echo "FAIL: $V is not higher than $cur"; exit 1; }
fail=0
git rev-parse -q --verify "refs/tags/v$V" >/dev/null && { echo "FAIL: tag v$V exists locally"; fail=1; }
[ -z "$(git ls-remote --tags origin "refs/tags/v$V")" ] || { echo "FAIL: tag v$V exists on origin"; fail=1; }
if rel=$(gh release view "v$V" --repo "$R" --json isDraft --jq 'if .isDraft then "a draft GitHub release" else "a GitHub release" end' 2>&1); then
  echo "FAIL: $rel for v$V exists"; fail=1
elif [ "$rel" != "release not found" ]; then
  echo "FAIL: couldn't check for a GitHub release for v$V: $rel"; fail=1
fi
[ -z "$(git ls-remote --heads origin "release-$V")" ] || { echo "FAIL: branch release-$V exists on origin"; fail=1; }
git rev-parse -q --verify "refs/heads/release-$V" >/dev/null && { echo "FAIL: branch release-$V exists locally"; fail=1; }
[ "$fail" = 0 ] && echo "PASS: $V is higher than $cur, and no tag, release or branch uses it"
exit "$fail"
```

```bash
python3 - "$V" <<'EOF'
import json, sys, urllib.error, urllib.request
v = sys.argv[1]
headers = {"User-Agent": "cscf-release-runbook (+https://github.com/AWS-Continuum/continuum-supply-chain-firewall)"}
def get(url):
    try:
        with urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=30) as response:
            return json.load(response)
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return None
        raise
checks = {
    # npm keeps a time entry for every version ever published, unpublished ones included.
    "npm": lambda: v in (get("https://registry.npmjs.org/@aws-continuum%2Fcontinuum-supply-chain-firewall") or {}).get("time", {}),
    "PyPI": lambda: get(f"https://pypi.org/pypi/aws-continuum-supply-chain-firewall/{v}/json") is not None,
    "crates.io": lambda: get(f"https://crates.io/api/v1/crates/continuum-supply-chain-firewall/{v}") is not None,
    "RubyGems": lambda: any(g["number"] == v for g in get("https://rubygems.org/api/v1/versions/continuum-supply-chain-firewall.json") or []),
}
result = {}
for name, check in checks.items():
    try:
        result[name] = "present" if check() else "absent"
    except Exception as error:
        result[name] = f"error: {error}"
for name, found in result.items():
    print(f"{name:10} {v:8} {found}")
if any(found.startswith("error") for found in result.values()):
    sys.exit(2)
sys.exit(1 if "present" in result.values() else 0)
EOF
set_state last_step 4
```

**Constraints:**
- You MUST run the first block before the registry block, and You MUST hard stop when it exits 1, because a tag, release or branch with this name means another release attempt exists.
- You MUST treat a draft release for the tag as a blocker, because `github-release.yml` refuses to run when `gh release view` finds one, and that check comes after every registry has published. `gh release view` finds drafts by their tag. The REST tag lookup doesn't.
- If the registry block exits 1, You MUST hard stop and ask the operator for a new new_version, because no registry lets a published version be published again.
- If the registry block exits 2, You MUST run it again after 1 minute, up to 3 times, then report the error.

### 5. Bump the version

Set the version in `Cargo.toml`, let Cargo update its own entry in `Cargo.lock`, and prove nothing else changed.

```bash
[ -z "$(git status --porcelain)" ] || { echo "FAIL: the working tree isn't clean"; git status --short; exit 1; }
git fetch -q origin main
if [ "$MODE" = release ]; then git switch -c "release-$V" origin/main; else git switch --detach origin/main; fi
set_state base_sha "$(git rev-parse HEAD)"; echo "base: $(git rev-parse HEAD)"
old=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
echo "tracked files with $old before the bump:"; git grep -nwF "$old" -- . ':!docs/licenses' ':!THIRD-PARTY-LICENSES' || true
python3 - "$old" "$V" <<'EOF'
import pathlib, sys
old, new = sys.argv[1:]
path = pathlib.Path("Cargo.toml")
text = path.read_text()
line = f'\nversion = "{old}"\n'
if not text.startswith("[package]\n") or text.count(line) != 1:
    sys.exit("FAIL: Cargo.toml doesn't have exactly one top-level version line")
path.write_text(text.replace(line, f'\nversion = "{new}"\n', 1))
EOF
cargo update --workspace
git diff --numstat
[ "$(git diff --numstat | sort)" = "$(printf '1\t1\tCargo.lock\n1\t1\tCargo.toml')" ] || { echo "FAIL: the bump changed more than one line in each file"; exit 1; }
[ "$(grep -A1 -x 'name = "continuum-supply-chain-firewall"' Cargo.lock | tail -n 1)" = "version = \"$V\"" ] || { echo "FAIL: Cargo.lock's own entry isn't $V"; exit 1; }
[ "$(cargo metadata --locked --no-deps --format-version 1 | jq -r '.packages[0].version')" = "$V" ] || { echo "FAIL: cargo metadata doesn't report $V"; exit 1; }
left=$(git grep -nwF "$old" -- . ':!docs/licenses' ':!THIRD-PARTY-LICENSES' ':!Cargo.lock' || true)
[ -z "$left" ] || { echo "FAIL: $old is still in:"; echo "$left"; exit 1; }
echo "PASS: $old -> $V in Cargo.toml and Cargo.lock only"; git diff
set_state last_step 5
```

**Constraints:**
- You MUST hard stop on any `FAIL` line, because a bump that touches other lines needs a human to look at it.
- You MUST NOT run `cargo update` without `--workspace`, because it also moves third-party crates to newer versions. On 2026-12-08 it would have moved about 30.
- You MUST NOT edit `README.md`, `npm/package.json`, `docs/licenses/` or `THIRD-PARTY-LICENSES`, because none of them carries the version. The README badges read the version from the registries.
- If a rerun of this block fails because an earlier attempt stopped part way, You MUST follow [Step 5 or Step 7 stopped part way](#step-5-or-step-7-stopped-part-way).

### 6. Run the local checks

Run the checks `AGENTS.md` requires before a commit, the license check, and the packaging check `publish-crates` depends on. `cargo test` also runs the end-to-end tests with the real package managers on `PATH`, and skips any that isn't installed. With a warm build cache the block took about a minute on 2026-12-08. In a fresh worktree, expect 3 to 4 minutes. `cargo publish` may warn that a locked dependency is yanked. That warning doesn't fail the block or the release.

```bash
[ "$(git status --porcelain | sort)" = "$(printf ' M Cargo.lock\n M Cargo.toml')" ] || { echo "FAIL: expected only the bump"; git status --short; exit 1; }
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
cargo test --locked
scripts/check-licenses.py
cargo publish --dry-run --locked --allow-dirty
[ "$(git status --porcelain | sort)" = "$(printf ' M Cargo.lock\n M Cargo.toml')" ] || { echo "FAIL: a check changed tracked files"; git status --short; exit 1; }
echo "PASS: local checks"
set_state last_step 6
```

**Constraints:**
- You MUST run every command in the block. You MUST NOT skip `cargo test` because a version bump looks harmless, because `AGENTS.md` requires all four Cargo checks before each commit.
- You MUST NOT run `scripts/check-licenses.py --write` for a version-only bump, because the license list and `THIRD-PARTY-LICENSES` name crates without versions and list only third-party crates. If the check fails, You MUST hard stop and report it.
- You MUST NOT drop `--dry-run` from `cargo publish`, because a real publish is permanent. `--allow-dirty` is needed only because the bump isn't committed yet. The first line of the block limits the uncommitted changes to the bump.
- If end-to-end tests fail before any package installs, You MUST follow [Local end-to-end tests fail or hang before installing anything](#local-end-to-end-tests-fail-or-hang-before-installing-anything), fix the environment, and run the block again once.
- If `cargo test` prints `has been running for over 60 seconds` for npm or pip tests, You MUST stop it and follow the same entry. You MUST do the same when the block hasn't finished 10 minutes after the build. A broken package manager can make its tests hang instead of fail, and `cargo test` prints nothing about a hung test until it ends.
- If the end-to-end tests still fail or hang after the environment fix, You MUST hard stop and report. The operator decides whether CI's `e2e` and `e2e-linux` runs, which Step 9 requires, can stand in for them.
- If any other check fails, You MUST hard stop and report the failing command and its error.

### 7. Commit, push and open the pull request

In `dry-run` mode this step reports and ends the run. In `release` mode it commits the bump, pushes `release-<new_version>`, and opens the pull request. PR #31 (1.0.0) used the title `Set the version to 1.0.0`, and both past bumps used a branch named `release-X.Y.Z`.

```bash
if [ "$MODE" = dry-run ]; then
  echo "STOP: dry-run ends here. Nothing was committed, pushed, dispatched or tagged."
  echo "base: $(state base_sha)"; git status --short; git diff
  set_state last_step 7; exit 0
fi
if [ -z "$(state pr_number)" ]; then
  git add Cargo.toml Cargo.lock
  git commit -m "Set the version to $V"
  git push -u origin "release-$V"
  gh pr create --repo "$R" --base main --head "release-$V" --title "Set the version to $V" --body "Sets the version to $V.

### Testing

- \`cargo fmt --check\`, \`cargo clippy --locked --all-targets -- -D warnings\`, \`cargo build --locked\` and \`cargo test --locked\` pass.
- \`scripts/check-licenses.py\` passes without \`--write\`.
- \`cargo publish --dry-run --locked\` packages and verifies \`continuum-supply-chain-firewall v$V\`."
  set_state pr_number "$(gh pr view "release-$V" --repo "$R" --json number --jq .number)"
fi
echo "PR: https://github.com/$R/pull/$(state pr_number)"
set_state last_step 7
```

**Constraints:**
- In `dry-run` mode You MUST stop after this block and report the base commit, the `git status --short` output and the diff.
- You MUST NOT add other changes to the version commit, because the reviewer approves a version-only change. PR #31 (1.0.0) changed only `Cargo.toml` and `Cargo.lock`.
- If `git push` or `gh pr create` fails, You MUST hard stop and report the error, because a half-created branch or PR needs a human to clean up.
- If a rerun stops at `git commit` with `nothing to commit`, You MUST follow [Step 5 or Step 7 stopped part way](#step-5-or-step-7-stopped-part-way).

### 8. Run release.yml from the release branch

A run from a branch builds the executables, and builds and tests the npm, wheel and gem packages. It skips `release-version` and all five publish jobs. `publish-github` skips because it needs `publish-rubygems`. The run requests no environment approval and creates no GitHub Release. It doesn't cover the GitHub Release archives. `scripts/package-release.sh` and `scripts/test-release-packages.sh` run only inside `publish-github`, after every registry has published (see [Open decisions](#open-decisions), item 12). Step 6's `cargo publish --dry-run` covers the crate.

```bash
head=$(git rev-parse HEAD)
find_run() {
  gh run list --repo "$R" --workflow release.yml --branch "release-$V" --event workflow_dispatch --limit 5 --json databaseId,headSha \
    | jq -r --arg h "$head" '[.[] | select(.headSha == $h)][0].databaseId // empty'
}
if [ -z "$(state branch_run_id)" ]; then
  run=$(find_run)
  if [ -n "$run" ]; then
    echo "found an existing branch run for $head: $run"
  else
    gh workflow run release.yml --repo "$R" --ref "release-$V"
    for _ in $(seq 1 24); do run=$(find_run); [ -n "$run" ] && break; sleep 5; done
  fi
  [ -n "${run:-}" ] || { echo "FAIL: no release.yml run for $head"; exit 1; }
  set_state branch_run_id "$run"
fi
echo "branch run: https://github.com/$R/actions/runs/$(state branch_run_id)"
```

```bash
run=$(state branch_run_id)
view=$(gh run view "$run" --repo "$R" --json status,conclusion,headSha,jobs)
[ "$(jq -r .status <<<"$view")" = completed ] || { echo "WAIT: $(jq -r '[.jobs[] | select(.status != "completed")] | length' <<<"$view") jobs left"; exit 3; }
jq -r '.jobs[] | select(.conclusion != "success") | "\(.name)\t\(.conclusion)"' <<<"$view"
[ "$(jq -r .conclusion <<<"$view")" = success ] || { echo "FAIL: the branch run failed"; exit 1; }
[ "$(jq -r '[.jobs[] | select(.name | test("^(release-version|publish-)")) | .conclusion] | unique | join(",")' <<<"$view")" = skipped ] \
  || { echo "FAIL: release-version or a publish job didn't skip"; exit 1; }
[ "$(gh api "repos/$R/actions/runs/$run/approvals" --jq length)" = 0 ] || { echo "FAIL: a deployment of the branch run was approved"; exit 1; }
echo "PASS: branch run built and tested the registry packages and published nothing"
set_state last_step 8
```

**Constraints:**
- You MUST run the first block once. On a resume it finds `branch_run_id`, or an existing run for the branch's head commit, and starts nothing.
- If the second block exits 3, You MUST wait 5 minutes and run it again, up to 12 times (60 minutes), then report. A branch run took about 24 minutes on 2026-12-07.
- You MAY run Step 9's check while this run is in progress.
- The check counts `publish-github` whether the jobs API names it `publish-github` or `publish-github / github-release`, because both start with `publish-`. No branch run has shown it yet.
- If the run fails, You MUST report the failed jobs. If every failed job matches [SLES package installs fail](#sles-package-installs-fail), You MAY run `gh run rerun <run> --repo "$R" --failed` once and wait again, because a branch run can't publish. Otherwise You MUST hard stop.

### 9. Wait for pull request CI

The push to `release-<new_version>` runs `ci`, `licenses`, `e2e` and `e2e-linux`. The pull request runs `ci` and `licenses` again. The `pull_request` copies of `e2e` and `e2e-linux` skip on a branch from this repository, because the `push` copies already run the same tests. The pull request shows three skipped checks: `build e2e on ${{ matrix.runner }}`, `e2e ${{ matrix.distro }} on ${{ matrix.runner }}` and `e2e on ${{ matrix.runner }}`.

```bash
pr=$(state pr_number); head=$(gh api "repos/$R/pulls/$pr" --jq .head.sha); echo "PR #$pr head: $head"
runs=$(gh api "repos/$R/actions/runs?head_sha=$head&per_page=100" --jq '[.workflow_runs[] | select(.event == "push" or .event == "pull_request") | {id, name, event, status, conclusion}]')
jq -r '.[] | "\(.name)\t\(.event)\t\(.status)\t\(.conclusion // "-")"' <<<"$runs" | sort
for want in ci/push licenses/push e2e/push e2e-linux/push ci/pull_request licenses/pull_request; do
  jq -e --arg w "$want" 'any(.[]; "\(.name)/\(.event)" == $w)' <<<"$runs" >/dev/null || { echo "WAIT: no $want run yet"; exit 3; }
done
if jq -e 'any(.[]; .status != "completed")' <<<"$runs" >/dev/null; then echo "WAIT: runs in progress"; exit 3; fi
bad=$(jq -r '.[] | select(.conclusion != "success" and .conclusion != "skipped") | .id' <<<"$runs")
if [ -n "$bad" ]; then
  echo "FAIL: failed jobs:"
  for id in $bad; do gh api "repos/$R/actions/runs/$id/jobs?per_page=100" --jq '.jobs[] | select(.conclusion == "failure") | "  \(.name)\t\(.html_url)"'; done
  exit 1
fi
skipped=$(jq -r '[.[] | select(.conclusion == "skipped") | "\(.name)/\(.event)"] | sort | join(" ")' <<<"$runs")
[ "$skipped" = "e2e-linux/pull_request e2e/pull_request" ] || { echo "FAIL: unexpected skipped runs: $skipped"; exit 1; }
echo "PASS: PR CI green; only the pull_request copies of e2e and e2e-linux skipped"
set_state last_step 9
```

**Constraints:**
- If the block exits 3, You MUST wait 5 minutes and run it again, up to 12 times, then report.
- If every failed job matches [SLES package installs fail](#sles-package-installs-fail), You MAY rerun the failed jobs of that run once with `gh run rerun <run-id> --repo "$R" --failed`, then run the block again. Otherwise You MUST hard stop and report.
- You MUST NOT go to Step 10 until both this step and Step 8 pass, because the reviewer approves a branch whose registry packages are known to build and pass their tests. Step 10's first block checks the branch run again.

### 10. Get an approving review and merge

Nothing in the repository requires a review before a merge. This step requires one. The reviewer must be a person other than the author who has write access to the repository, and the approval must be on the current head commit. The first block also checks that Step 8's branch run succeeded on that commit.

```bash
pr=$(state pr_number); info=$(gh api "repos/$R/pulls/$pr")
author=$(jq -r .user.login <<<"$info"); head=$(jq -r .head.sha <<<"$info")
[ -n "$(state branch_run_id)" ] || { echo "FAIL: no branch run is recorded. Run Step 8 first"; exit 1; }
brun=$(gh run view "$(state branch_run_id)" --repo "$R" --json status,conclusion,headSha)
[ "$(jq -r .headSha <<<"$brun")" = "$head" ] || { echo "FAIL: branch run $(state branch_run_id) is on $(jq -r .headSha <<<"$brun"), not the PR head $head"; exit 1; }
[ "$(jq -r .status <<<"$brun")" = completed ] || { echo "WAIT: branch run $(state branch_run_id) is $(jq -r .status <<<"$brun")"; exit 3; }
[ "$(jq -r .conclusion <<<"$brun")" = success ] || { echo "FAIL: branch run $(state branch_run_id) concluded $(jq -r .conclusion <<<"$brun")"; exit 1; }
latest=$(gh api "repos/$R/pulls/$pr/reviews?per_page=100" | jq --arg a "$author" '[.[] | select(.user.type == "User" and .user.login != $a and (.state == "APPROVED" or .state == "CHANGES_REQUESTED" or .state == "DISMISSED"))] | group_by(.user.login) | map(last)')
approvers=""
for u in $(jq -r --arg h "$head" '.[] | select(.state == "APPROVED" and .commit_id == $h) | .user.login' <<<"$latest"); do
  access=$(gh api "repos/$R/collaborators/$u/permission" --jq .permission) || access=unknown
  case "$access" in
    admin|write) approvers="$approvers${approvers:+,}$u" ;;
    *) echo "NOT COUNTED: $u approved, but has $access access" ;;
  esac
done
blockers=$(jq -r '[.[] | select(.state == "CHANGES_REQUESTED") | .user.login] | join(",")' <<<"$latest")
echo "author: $author; head: $head; approved on head by: ${approvers:-nobody}; changes requested by: ${blockers:-nobody}"
[ -z "$blockers" ] || { echo "FAIL: changes requested"; exit 1; }
[ -n "$approvers" ] || { echo "WAIT: needs an approving review on $head from someone other than $author"; exit 3; }
echo "PASS: approved"
```

After a human merges, or after you merge on an explicit go-ahead with `gh pr merge "$(state pr_number)" --repo "$R" --merge`, record the merge commit:

```bash
pr=$(state pr_number)
read -r merged sha < <(gh api "repos/$R/pulls/$pr" --jq '"\(.merged) \(.merge_commit_sha)"')
[ "$merged" = true ] || { echo "WAIT: PR #$pr isn't merged"; exit 3; }
set_state merge_sha "$sha"; echo "PASS: merged as $sha"
set_state last_step 10
```

**Constraints:**
- If the first block exits 3 because the branch run is still in progress, You MUST wait 5 minutes and run it again, as in Step 8.
- If the first block reports that the branch run isn't on the PR head or didn't succeed, You MUST hard stop and report, because the reviewer would approve a commit whose registry packages haven't passed a branch run.
- You MUST ask the operator to get a review when the first block exits 3 with `WAIT: needs an approving review`, and You MUST NOT approve the pull request yourself, because the approval is the human check on the change. Run the block again when the operator says the review is done.
- If the block prints `NOT COUNTED`, You MUST tell the operator, because only an approval from someone with write access counts.
- You MUST NOT merge until the first block passes and the operator says to merge, because the merge puts the version on `main` for everyone.
- If you merge, You MUST use `--merge`, because past releases tagged a merge commit and `--squash` or `--rebase` would change that.
- If the second block exits 3, You MUST wait for the merge and run it again.

### 11. Wait for main CI on the merge commit

`main` runs `ci`, `licenses`, `e2e`, `e2e-linux` and `3pverification` on the merge commit. Run Step 3's block with the merge commit set:

```bash
CHECK_SHA=$(state merge_sha)
```

Prepend that line to Step 3's block, after the preamble, and run them as one script.

**Constraints:**
- You MUST follow Step 3's constraints for exit codes 3 and 1.
- When the block passes, You MUST run `set_state last_step 11` as its own script with the preamble.
- You MUST NOT tag a merge commit whose `main` CI failed, because the release run would publish the code those tests rejected.

### 12. Tag the merge commit

Check the commit, ask for the go-ahead, then push an annotated tag. Pushing the tag also starts `ci`, `licenses`, `e2e` and `e2e-linux` on the tag ref. Those runs don't gate publishing.

```bash
sha=$(state merge_sha); git fetch -q origin main --tags
git merge-base --is-ancestor "$sha" origin/main || { echo "FAIL: $sha isn't on main"; exit 1; }
got=$(git show "$sha:Cargo.toml" | sed -n 's/^version = "\(.*\)"$/\1/p' | head -n 1)
[ "$got" = "$V" ] || { echo "FAIL: Cargo.toml at $sha says $got, not $V"; exit 1; }
remote=$(git ls-remote origin "refs/tags/v$V" "refs/tags/v$V^{}" | awk 'END { print $1 }')
if [ -n "$remote" ]; then
  [ "$remote" = "$sha" ] || { echo "FAIL: v$V is already on origin and points at $remote, not $sha"; exit 1; }
  set_state tag "v$V"; set_state last_step 12
  echo "ALREADY TAGGED: origin's v$V points at $sha"; exit 0
fi
echo "READY: tag v$V on $sha ($(git log -1 --format=%s "$sha")), Cargo.toml version $got"
```

After the operator says to push the tag:

```bash
sha=$(state merge_sha)
git rev-parse -q --verify "refs/tags/v$V" >/dev/null || git tag -a "v$V" -m "v$V" "$sha"
[ "$(git rev-parse "v$V^{commit}")" = "$sha" ] || { echo "FAIL: local v$V isn't on $sha"; exit 1; }
git push origin "refs/tags/v$V"
remote=$(git ls-remote origin "refs/tags/v$V" "refs/tags/v$V^{}" | awk 'END { print $1 }')
[ "$remote" = "$sha" ] || { echo "FAIL: origin's v$V points at ${remote:-nothing}"; exit 1; }
set_state tag "v$V"; echo "PASS: v$V -> $sha"
set_state last_step 12
```

**Constraints:**
- You MUST show the `READY` line to the operator and wait for an explicit go-ahead before the second block, because the tag is the ref every registry's provenance will point at.
- If the first block prints `ALREADY TAGGED`, You MUST skip the second block and go to Step 13, because an earlier run pushed the tag before it could record it.
- You MUST NOT move or delete a pushed tag yourself, because once any registry has the version the tag must stay where it is.
- If the push is refused, You MUST hard stop and report the error.

### 13. Start the release run from the tag

Ask for the go-ahead, then dispatch `release.yml` from the tag. The run uses the workflow files at the tag.

```bash
sha=$(state merge_sha)
if [ -z "$(state release_run_id)" ]; then
  found=$(gh run list --repo "$R" --workflow release.yml --branch "v$V" --event workflow_dispatch --limit 5 --json databaseId,headSha \
    | jq -r --arg h "$sha" '[.[] | select(.headSha == $h)][0].databaseId // empty')
  [ -z "$found" ] || { echo "FAIL: release run $found already exists for v$V on $sha"; exit 1; }
  gh workflow run release.yml --repo "$R" --ref "v$V"
  for _ in $(seq 1 24); do
    run=$(gh run list --repo "$R" --workflow release.yml --branch "v$V" --event workflow_dispatch --limit 5 --json databaseId,headSha \
      | jq -r --arg h "$sha" '[.[] | select(.headSha == $h)][0].databaseId // empty')
    [ -n "$run" ] && break; sleep 5
  done
  [ -n "${run:-}" ] || { echo "FAIL: no release.yml run for v$V"; exit 1; }
  set_state release_run_id "$run"
fi
run=$(state release_run_id)
[ "$(gh run view "$run" --repo "$R" --json headSha --jq .headSha)" = "$sha" ] || { echo "FAIL: run $run isn't on $sha"; exit 1; }
echo "PASS: release run https://github.com/$R/actions/runs/$run on $sha"
set_state last_step 13
```

**Constraints:**
- You MUST get an explicit go-ahead from the operator before running the block, because the run will ask the reviewers to publish.
- You MUST NOT dispatch with `--ref main` or a branch, because only a run from the tag passes `release-version`.
- If the block reports an existing run, You MUST NOT start another, because two runs for one tag would race to publish. You MUST ask the operator whether it is this release's run, and record it with `set_state release_run_id <run>` only if they confirm.

### 14. Watch the publish chain

The chain waits for each environment in turn. `publish-pypi` needs `release-version` and every build and package job. `publish-npm` needs `publish-pypi`, `publish-crates` needs `publish-npm`, `publish-rubygems` needs `publish-crates`, and `publish-github` needs `publish-rubygems`. The 1.0.1 run took about 47 minutes, including the approvals. It had no `publish-github`, and no run has shown that job yet.

The jobs API names a job of a called workflow `<caller job> / <called job>`, for example `build / aarch64-apple-darwin` and `npm / package`. `publish-github` runs `github-release.yml`'s job `github-release` and should show as `publish-github / github-release`. The block compares the part of each name before ` / `. It counts the job under either name.

| Job | Environment | What it needs | What it runs |
| --- | --- | --- | --- |
| `release-version` | none | A `refs/tags/v*` ref equal to `v` plus the `Cargo.toml` version, and no GitHub release for the tag | `sed` on `Cargo.toml`, then `gh release view` for the tag |
| `publish-pypi` | `pypi` | The `wheel-packages` artifact (8 wheels) and an OIDC token | `pypa/gh-action-pypi-publish` v1.14.3, which also uploads attestations |
| `publish-npm` | `npm` | The `npm-packages` artifact, Node 24 and npm 11 | `npm publish ./packages/*.tgz --access public` |
| `publish-crates` | `crates` | A checkout of the tag, stable Rust, and a token from `rust-lang/crates-io-auth-action` v1.0.6 | `cargo publish --locked` |
| `publish-rubygems` | `rubygems` | The `gem-packages` artifact (6 gems) and `rubygems/configure-rubygems-credentials` v2.2.0 | `gem push` for each gem |
| `publish-github` | `github-release` | The 6 `cscf-*` executable artifacts of this run, a tag equal to `v` plus the `Cargo.toml` version, and no release for the tag | `github-release.yml`: `scripts/package-release.sh` and `scripts/test-release-packages.sh`, `actions/attest-build-provenance` v4.2.2 for each archive listed in `SHA256SUMS`, then `gh release create` with the 7 files |

```bash
run=$(state release_run_id)
view=$(gh run view "$run" --repo "$R" --json status,conclusion,headSha,jobs)
[ "$(jq -r .headSha <<<"$view")" = "$(state merge_sha)" ] || { echo "FAIL: run $run isn't on the tagged commit"; exit 1; }
jq -r '.jobs[] | select(.name | test("^(release-version|publish-)")) | "\(.name)\t\(.status)\t\(.conclusion // "-")"' <<<"$view"
jq -r '.jobs[] | select(.conclusion == "failure" or .conclusion == "cancelled" or .conclusion == "timed_out") | "FAILED JOB: \(.name) (\(.conclusion))\t\(.url)"' <<<"$view"
gh api "repos/$R/actions/runs/$run/pending_deployments" \
  --jq '.[] | "WAITING FOR APPROVAL: environment \(.environment.name); reviewers \([.reviewers[].reviewer | .login // .slug] | join(","))"'
[ "$(jq -r .status <<<"$view")" = completed ] || { echo "WAIT: run $run is $(jq -r .status <<<"$view")"; exit 3; }
for job in release-version publish-pypi publish-npm publish-crates publish-rubygems publish-github; do
  got=$(jq -r --arg j "$job" '[.jobs[] | select((.name | split(" / ")[0]) == $j) | .conclusion // .status] | unique | join(",")' <<<"$view")
  [ "$got" = success ] || { echo "FAIL: $job is ${got:-missing from run $run}"; exit 1; }
done
[ "$(jq -r .conclusion <<<"$view")" = success ] || { echo "FAIL: the run's conclusion is $(jq -r .conclusion <<<"$view")"; exit 1; }
echo "PASS: all five publish jobs succeeded"
set_state last_step 14
```

**Constraints:**
- If the block prints `WAITING FOR APPROVAL`, You MUST tell the operator which environment is waiting and who can approve it, and You MUST NOT approve it, because the approval is the human check on what gets published.
- If the block exits 3, You MUST wait 5 minutes and run it again. If 12 runs in a row print `WAITING FOR APPROVAL` for the same environment, You MUST report and stop. Starting this runbook again resumes here from the state file.
- If the block exits 1 and every `FAILED JOB` line names a build, package or test job, You MUST report that nothing was published, because every publish job needs those jobs. If they match [SLES package installs fail](#sles-package-installs-fail), You MUST ask the operator whether to rerun the failed jobs with `gh run rerun <run> --repo "$R" --failed`, and tell them the publish jobs will wait for approval again. Otherwise You MUST hard stop and report.
- If the block exits 1 and a `FAILED JOB` line names `release-version`, You MUST hard stop, read the job's log, and follow [Tag doesn't match the version](#tag-doesnt-match-the-version) or [A GitHub release for the tag already exists](#a-github-release-for-the-tag-already-exists), whichever the log shows. Nothing was published.
- If the block exits 1 and a `FAILED JOB` line names `publish-pypi`, `publish-npm`, `publish-crates` or `publish-rubygems`, You MUST hard stop, report which registries already have the version (Step 4's registry block), and follow [A publish job failed](#a-publish-job-failed).
- If the block exits 1 and the only `FAILED JOB` line names `publish-github`, You MUST hard stop and follow [publish-github failed](#publish-github-failed), because all four registries have the version and only the GitHub Release is missing.
- If the block exits 1 with no `FAILED JOB` line, You MUST hard stop, run Step 4's registry block, and report its output and the `FAIL` line, because a publish job may be missing or skipped after earlier registries published.

### 15. Check the registries and the GitHub Release

Check each registry by API for the exact version, the expected files and the trusted publisher. Registry pages and APIs can lag a few minutes behind a publish. Then check the GitHub Release that `publish-github` created. Run both blocks. Both must pass.

```bash
python3 - "$V" "$(state release_run_id)" "$(state merge_sha)" <<'EOF'
import json, sys, urllib.error, urllib.request
v, run_id, sha = sys.argv[1:]
repo = "AWS-Continuum/continuum-supply-chain-firewall"
def get(url, accept="application/json"):
    headers = {"User-Agent": f"cscf-release-runbook (+https://github.com/{repo})", "Accept": accept}
    with urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=60) as response:
        return json.load(response)
problems = []
def check(name, ok, detail):
    print(f"{'PASS' if ok else 'FAIL'}  {name}: {detail}")
    if not ok:
        problems.append(name)
def registry(name, test):
    try:
        test()
    except Exception as error:
        check(name, False, f"error: {error}")
def npm():
    doc = get("https://registry.npmjs.org/@aws-continuum%2Fcontinuum-supply-chain-firewall")
    meta = doc.get("versions", {}).get(v, {})
    check("npm version", bool(meta), v if meta else "missing")
    check("npm latest", doc.get("dist-tags", {}).get("latest") == v, doc.get("dist-tags", {}).get("latest"))
    check("npm provenance", "provenance" in meta.get("dist", {}).get("attestations", {}), meta.get("dist", {}).get("attestations", {}).get("url"))
    check("npm trusted publisher", "trustedPublisher" in meta.get("_npmUser", {}), meta.get("_npmUser", {}).get("name"))
def pypi():
    tags = ["macosx_10_12_x86_64", "macosx_11_0_arm64", "manylinux_2_17_aarch64.manylinux2014_aarch64",
            "manylinux_2_17_x86_64.manylinux2014_x86_64", "musllinux_1_2_aarch64", "musllinux_1_2_x86_64",
            "win_amd64", "win_arm64"]
    expected = sorted(f"aws_continuum_supply_chain_firewall-{v}-py3-none-{tag}.whl" for tag in tags)
    files = sorted(f["filename"] for f in get(f"https://pypi.org/pypi/aws-continuum-supply-chain-firewall/{v}/json")["urls"])
    check("PyPI files", files == expected, f"{len(files)} files, expected the {len(expected)} wheels")
    attested = 0
    for name in files:
        bundles = get(f"https://pypi.org/integrity/aws-continuum-supply-chain-firewall/{v}/{name}/provenance",
                      "application/vnd.pypi.integrity.v1+json")["attestation_bundles"]
        attested += any(b["publisher"].get("repository") == repo and b["publisher"].get("workflow") == "release.yml"
                        and b["publisher"].get("environment") == "pypi" for b in bundles)
    check("PyPI attestations", attested == len(expected), f"{attested} files published by release.yml in environment pypi")
def crates():
    version = get(f"https://crates.io/api/v1/crates/continuum-supply-chain-firewall/{v}")["version"]
    publisher = version.get("trustpub_data") or {}
    check("crates.io version", not version["yanked"], f"{v}, yanked={version['yanked']}")
    check("crates.io trusted publisher", publisher.get("repository") == repo and publisher.get("run_id") == run_id
          and publisher.get("sha") == sha, json.dumps(publisher))
def rubygems():
    platforms = sorted(g["platform"] for g in get("https://rubygems.org/api/v1/versions/continuum-supply-chain-firewall.json")
                       if g["number"] == v)
    expected = ["aarch64-linux", "aarch64-mingw-ucrt", "arm64-darwin", "x64-mingw-ucrt", "x86_64-darwin", "x86_64-linux"]
    check("RubyGems platforms", platforms == expected, ", ".join(platforms) or "none")
for name, test in [("npm", npm), ("PyPI", pypi), ("crates.io", crates), ("RubyGems", rubygems)]:
    registry(name, test)
sys.exit(1 if problems else 0)
EOF
```

```bash
rel=$(gh release view "v$V" --repo "$R" --json tagName,name,isDraft,isPrerelease,assets,url 2>&1) || { echo "FAIL: no GitHub release for v$V ($rel)"; exit 1; }
want="SHA256SUMS"
for t in x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-apple-darwin aarch64-apple-darwin x86_64-pc-windows-msvc aarch64-pc-windows-msvc; do
  case "$t" in *-windows-*) want="$want cscf-$V-$t.zip" ;; *) want="$want cscf-$V-$t.tar.gz" ;; esac
done
want=$(tr ' ' '\n' <<<"$want" | LC_ALL=C sort | paste -sd ' ' -)
have=$(jq -r '.assets[].name' <<<"$rel" | LC_ALL=C sort | paste -sd ' ' -)
fail=0
check() { if [ "$2" = "$3" ]; then echo "PASS  $1: $2"; else echo "FAIL  $1: $2, expected $3"; fail=1; fi; }
check "GitHub release title" "$(jq -r .name <<<"$rel")" "cscf $V"
check "GitHub release draft" "$(jq -r .isDraft <<<"$rel")" false
check "GitHub release pre-release" "$(jq -r .isPrerelease <<<"$rel")" false
check "GitHub release assets" "$have" "$want"
check "GitHub release upload state" "$(jq -r '[.assets[].state] | unique | join(",")' <<<"$rel")" uploaded
echo "release: $(jq -r .url <<<"$rel")"
[ "$fail" = 0 ] || exit 1
set_state last_step 15
```

**Constraints:**
- If the registry block exits 1, You MUST run it again after 5 minutes, up to 3 times, because registry APIs can lag behind a publish. After that You MUST hard stop and report the `FAIL` lines.
- You MUST NOT count files or platforms yourself from registry web pages, because the block compares exact names.
- If the GitHub Release block exits 1, You MUST hard stop and report its `FAIL` lines, because `publish-github` only succeeds after `gh release create` has uploaded every file and published the release. A missing or draft release after Step 14 passed means someone changed it. You MUST NOT create, edit or delete the release yourself.

### 16. Run published.yml

`published.yml` reads the version from `Cargo.toml` on the ref it runs on. Its `download` job downloads that version from npm and PyPI. Six `test on` jobs test the npm package and the wheels: 4 on hosted macOS and Windows runners, and 2 on Linux runners that test each Linux distro. Three `cargo install on` jobs install the crate. The `decision` job, shown as `block and allow through the npm package`, checks that the npm package blocks a canary package and allows a clean one. It runs only from `main`. That makes 11 jobs. It doesn't test the gems. Step 17 checks them.

```bash
git fetch -q origin main
[ "$(git show origin/main:Cargo.toml | sed -n 's/^version = "\(.*\)"$/\1/p' | head -n 1)" = "$V" ] || { echo "FAIL: Cargo.toml on main isn't $V"; exit 1; }
main=$(git rev-parse origin/main)
after=$(gh run view "$(state release_run_id)" --repo "$R" --json updatedAt --jq .updatedAt)
find_run() {
  gh run list --repo "$R" --workflow published.yml --branch main --event workflow_dispatch --limit 10 --json databaseId,headSha,createdAt \
    | jq -r --arg h "$main" --arg t "$after" '[.[] | select(.headSha == $h and .createdAt > $t)][0].databaseId // empty'
}
if [ -z "$(state published_run_id)" ]; then
  run=$(find_run)
  if [ -n "$run" ]; then
    echo "found a published.yml run on $main that started after the release run finished: $run"
  else
    gh workflow run published.yml --repo "$R" --ref main
    for _ in $(seq 1 24); do run=$(find_run); [ -n "$run" ] && break; sleep 5; done
  fi
  [ -n "${run:-}" ] || { echo "FAIL: no published.yml run on $main"; exit 1; }
  set_state published_run_id "$run"
fi
echo "published run: https://github.com/$R/actions/runs/$(state published_run_id)"
```

```bash
run=$(state published_run_id)
view=$(gh run view "$run" --repo "$R" --json status,conclusion,jobs)
[ "$(jq -r .status <<<"$view")" = completed ] || { echo "WAIT"; exit 3; }
jq -r '.jobs[] | "\(.name)\t\(.conclusion)"' <<<"$view"
[ "$(jq '[.jobs[] | select(.conclusion == "success")] | length' <<<"$view")" = 11 ] || { echo "FAIL: not all 11 jobs succeeded"; exit 1; }
jq -e 'any(.jobs[]; .name == "block and allow through the npm package" and .conclusion == "success")' <<<"$view" >/dev/null || { echo "FAIL: the decision job didn't run"; exit 1; }
echo "PASS: published.yml passed all 11 jobs"
set_state last_step 16
```

**Constraints:**
- You MUST dispatch from `main`, because the `decision` job only runs there.
- You MUST run the first block once. On a resume it finds `published_run_id`, or a run on the same commit that started after the release run finished, and starts nothing.
- If the second block exits 3, You MUST wait 3 minutes and run it again, up to 20 times (60 minutes), then report.
- If only Linux `test on` jobs failed and they match [SLES package installs fail](#sles-package-installs-fail), You MAY run `gh run rerun <run> --repo "$R" --failed` once, because this workflow publishes nothing. Otherwise You MUST hard stop and report.

### 17. Check provenance, the gems and the release assets

Verify npm's registry signature and provenance, the PyPI attestations of every wheel, and the SHA-256 of every gem. Then run `cscf --version` from each install. Needs `npm`, and `uvx` from uv. Last, download the GitHub Release assets, check them against `SHA256SUMS`, and verify each archive's build provenance. That needs `sha256sum` or `shasum`, and gh 2.66.0 or later.

```bash
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT; cd "$work"
npm init -y >/dev/null
npm install --no-audit --no-fund --ignore-scripts "@aws-continuum/continuum-supply-chain-firewall@$V"
npm audit signatures | tee audit.txt
grep -q "1 package has a verified registry signature" audit.txt && grep -q "1 package has a verified attestation" audit.txt || { echo "FAIL: npm audit signatures"; exit 1; }
out=$(./node_modules/.bin/cscf --version); echo "npm package: $out"; [ "$out" = "cscf $V" ] || { echo "FAIL: npm cscf --version"; exit 1; }
curl -fsS "https://pypi.org/pypi/aws-continuum-supply-chain-firewall/$V/json" | jq -r '.urls[].filename' >wheels.txt
[ "$(wc -l <wheels.txt | tr -d ' ')" = 8 ] || { echo "FAIL: expected 8 wheels"; exit 1; }
while read -r wheel; do
  uvx pypi-attestations verify pypi --repository "https://github.com/$R" "pypi:$wheel"
done <wheels.txt
out=$(uvx --from "aws-continuum-supply-chain-firewall==$V" cscf --version); echo "wheel: $out"; [ "$out" = "cscf $V" ] || { echo "FAIL: wheel cscf --version"; exit 1; }
curl -fsS https://rubygems.org/api/v1/versions/continuum-supply-chain-firewall.json | jq -r --arg v "$V" '.[] | select(.number == $v) | "\(.platform) \(.sha)"' >gems.txt
[ "$(wc -l <gems.txt | tr -d ' ')" = 6 ] || { echo "FAIL: expected 6 gems"; exit 1; }
while read -r platform sha; do
  gem="continuum-supply-chain-firewall-$V-$platform.gem"
  curl -fsSLo "$gem" "https://rubygems.org/downloads/$gem"
  got=$( (sha256sum "$gem" 2>/dev/null || shasum -a 256 "$gem") | cut -d ' ' -f 1)
  [ "$got" = "$sha" ] || { echo "FAIL: $gem has SHA-256 $got, RubyGems lists $sha"; exit 1; }
  echo "OK: $gem matches RubyGems' SHA-256"
done <gems.txt
echo "PASS: npm signature and provenance, 8 PyPI attestations, 6 gem checksums"
```

If Ruby 2.7 or later is on `PATH`, also install the gem for this host into a temporary directory:

```bash
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
gem install --no-document --install-dir "$work" --bindir "$work/bin" continuum-supply-chain-firewall -v "$V"
out=$(GEM_HOME="$work" GEM_PATH="$work" "$work/bin/cscf" --version); echo "gem: $out"; [ "$out" = "cscf $V" ] || { echo "FAIL: gem cscf --version"; exit 1; }
echo "PASS: gem install on this host"
```

Then check the GitHub Release assets:

```bash
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT; cd "$work"
gh release download "v$V" --repo "$R" --dir .
ls -1
[ "$(wc -l <SHA256SUMS | tr -d ' ')" = 6 ] || { echo "FAIL: SHA256SUMS doesn't list 6 archives"; cat SHA256SUMS; exit 1; }
if command -v sha256sum >/dev/null; then sha256sum -c SHA256SUMS; else shasum -a 256 -c SHA256SUMS; fi || { echo "FAIL: an archive doesn't match SHA256SUMS"; exit 1; }
for archive in $(awk '{ print $2 }' SHA256SUMS); do
  gh attestation verify "$archive" --repo "$R" --format json >"$archive.json" || { echo "FAIL: gh attestation verify $archive"; exit 1; }
  jq -r --arg a "$archive" '.[0].verificationResult.signature.certificate | "OK: \($a) attested by \(.buildSignerURI // "?") for \(.sourceRepositoryRef // "?")"' "$archive.json"
done
echo "PASS: 6 archives match SHA256SUMS and have build provenance from $R"
```

**Constraints:**
- You MUST run the first block in an empty temporary directory, because `npm audit signatures` doesn't support global installs (`EAUDITGLOBAL`) and needs a local install to audit.
- You MUST NOT install any package globally, because the check must not change the operator's machine.
- You SHOULD run the second block when Ruby 2.7 or later is available, because nothing else runs the gems after publishing. If it isn't, You MUST say so in the final report.
- You MUST run the third block, because nothing else checks the archives after the workflow uploaded them.
- You MUST report the signer and ref that the third block prints. For a release that the tag's run made, the signer should end in `github-release.yml@refs/tags/v<new_version>`, and the ref should be `refs/tags/v<new_version>`. If they name another ref, You MUST say how the release was made, for example by the dispatch in [publish-github failed](#publish-github-failed).
- If a check fails, You MUST hard stop and report the failing line.
- When the checks pass, You MUST run `set_state last_step 17` as its own script with the preamble.

### 18. Check that the GitHub Release is Latest

`publish-github` creates the release with the title `cscf <version>`, fixed notes, and `--latest=true` unless a higher release already exists. Check that the workflow made the release and that GitHub shows it as Latest, then record its link for the report.

```bash
rel=$(gh release view "v$V" --repo "$R" --json tagName,author,publishedAt,url 2>&1) || { echo "FAIL: no GitHub release for v$V ($rel)"; exit 1; }
echo "release v$V: created by $(jq -r .author.login <<<"$rel"), published $(jq -r .publishedAt <<<"$rel")"
[ "$(jq -r .author.login <<<"$rel")" = "github-actions[bot]" ] || { echo "FAIL: v$V wasn't created by the workflow's token"; exit 1; }
latest=$(gh api "repos/$R/releases/latest" --jq .tag_name 2>/dev/null || true)
[ "$latest" = "v$V" ] || { echo "FAIL: the Latest release is ${latest:-none}, not v$V"; exit 1; }
set_state release_url "$(jq -r .url <<<"$rel")"
echo "PASS: v$V is the Latest release and the workflow created it: $(state release_url)"
set_state last_step 18
```

**Constraints:**
- You MUST NOT create, edit or delete the GitHub Release yourself, because `publish-github` creates it from the attested files, and its guard refuses to run when a release for the tag already exists.
- If the block exits 1, You MUST hard stop and report the `FAIL` line, because the workflow drops Latest only when a higher release exists, and Step 4 checked that `v<new_version>` is higher than the version on `main`.

### 19. Write the final report

⚠️ MANDATORY OUTPUT STEP

```bash
cat <<EOF
cscf $V released

| Item | Link |
| --- | --- |
| Pull request | https://github.com/$R/pull/$(state pr_number) |
| Tag | https://github.com/$R/tree/v$V ($(state merge_sha)) |
| Branch release run | https://github.com/$R/actions/runs/$(state branch_run_id) |
| Release run | https://github.com/$R/actions/runs/$(state release_run_id) |
| published.yml run | https://github.com/$R/actions/runs/$(state published_run_id) |
| GitHub release | $(state release_url) |
| npm | https://www.npmjs.com/package/@aws-continuum/continuum-supply-chain-firewall/v/$V |
| PyPI | https://pypi.org/project/aws-continuum-supply-chain-firewall/$V/ |
| crates.io | https://crates.io/crates/continuum-supply-chain-firewall/$V |
| RubyGems | https://rubygems.org/gems/continuum-supply-chain-firewall/versions |
EOF
set_state last_step 19
```

**Constraints:**
- The script output IS the report. You MUST NOT reformat, re-render or add commentary to the table, because the links come from the state file and a rewrite can change them.
- You MUST add one line after the table for anything a step skipped, such as the gem install in Step 17, and for a GitHub Release made by the dispatch in [publish-github failed](#publish-github-failed), with the link to that run (`github_release_run_id` in the state file).

## Examples

### Example 1: Dry run

**Input:**
- new_version: "1.0.2"
- mode: "dry-run"
- repo_dir: a fresh worktree from `git worktree add --detach <path> origin/main`
- state_dir: a scratch directory outside the worktree

**Expected Behavior:**
Steps 1 to 7 run. Step 4's registry block prints `absent` four times. Step 5 changes one line in `Cargo.toml` and one in `Cargo.lock`. Step 7 prints `STOP` and `git status --short` shows only ` M Cargo.lock` and ` M Cargo.toml`. Nothing is pushed. Remove the worktree with `git worktree remove --force <path>`.

### Example 2: Registry check for a used version

**Input:**
- new_version: "1.0.1"

**Expected Behavior:**
Step 4's registry block prints:

```text
npm        1.0.1    present
PyPI       1.0.1    present
crates.io  1.0.1    present
RubyGems   1.0.1    present
```

It exits 1, and the agent asks for a new version. For `1.0.0` only PyPI is `present`, and the block still exits 1.

### Example 3: Resume during the publish chain

**Input:**
- new_version: "1.0.2", with a state file whose `last_step` is "13"

**Expected Behavior:**
Step 1 prints `RESUME`. The agent goes to Step 14, reads `release_run_id`, and reports the environment that is waiting. It starts no new run.

## Troubleshooting

### A publish job failed

This entry covers `publish-pypi`, `publish-npm`, `publish-crates` and `publish-rubygems`. For `publish-github`, see [publish-github failed](#publish-github-failed). The chain stops at the first failed job. The jobs after it are skipped. GitHub lets a run be rerun for 30 days after it started.

1. Run Step 4's registry block to see which registries have the version.
2. Read the failed job's log with the job-logs API. The job ID is the number at the end of the job URL that Step 14 prints: `gh api repos/AWS-Continuum/continuum-supply-chain-firewall/actions/jobs/<job-id>/logs | tail -n 80`. With gh 2.59.0, `gh run view --log-failed` printed nothing for these runs.
3. Pick the fix:

| Cause | Fix |
| --- | --- |
| Transient: runner loss, network error, registry 5xx | Rerun the failed jobs: `gh run rerun <run> --repo AWS-Continuum/continuum-supply-chain-firewall --failed`. The rerun uses the tag's workflow files, which haven't changed. The environment asks for approval again. Needs the operator's go-ahead. |
| Registry setting, such as a trusted publisher mismatch | A maintainer with owner access on that registry fixes the setting. Then rerun the failed jobs, on the operator's go-ahead. |
| A bug in a workflow or a script | Fix it on `main` with a pull request. Rerunning can't help, because the tag still points at the old files. Release the fix as the next patch version. |

A version that any registry already has can't be published there again. Fix forward with the next patch version on all four registries. Release 1.0.0 reached PyPI and then failed at `publish-npm`. 1.0.1 was the fix forward, and 1.0.0 exists only on PyPI.

### No registry has the version yet

When the failure came before `publish-pypi` uploaded anything, two options remain. A human chooses:

- Release the next patch version. This needs no tag changes.
- Reuse the version. A maintainer deletes the tag, and the fix merges to `main` in its own pull request. Don't start again at Step 1, because `main` already has the version and Step 4 would fail. Instead, run `git tag -d "v$V" 2>/dev/null || true`, which removes the old local tag, then `set_state merge_sha <the fix's commit on main>`, `set_state tag ""`, `set_state release_run_id ""` and `set_state last_step 10`, as one script with the preamble. Continue at Step 11, which checks `main` CI on the new commit before Step 12 tags it. No ruleset stops a tag deletion, but anyone who fetched the old tag keeps it.

### Partial uploads

`publish-pypi` and `publish-rubygems` upload one file at a time. If one fails part way, the registry keeps the files already uploaded. A rerun fails on the first file that already exists, because `release.yml` doesn't skip existing files. Report which files are missing. The fix is a human decision.

### publish-github failed

All four registries have the version. Only the GitHub Release is missing. `publish-github` runs `github-release.yml` with this run's executables. Its guards stop it when the tag doesn't match `Cargo.toml`, when the build run isn't a successful `release.yml` run of the tag commit, or when `gh release view` finds a release or draft for the tag.

1. Read the failed job's log with the job-logs API, as in [A publish job failed](#a-publish-job-failed).
2. Look for a leftover release or draft: `gh release view vX.Y.Z --repo AWS-Continuum/continuum-supply-chain-firewall --json name,isDraft,assets`.
3. Pick the fix:

| Cause | Fix |
| --- | --- |
| Transient: runner loss, network error, GitHub 5xx, an attestation or upload error, and no release or draft is left | Rerun the failed jobs: `gh run rerun <run> --repo AWS-Continuum/continuum-supply-chain-firewall --failed`. Only `publish-github` runs again, because the registry jobs succeeded. It reads the executables from the same run, and `github-release` asks for approval again. Needs the operator's go-ahead, within 30 days of the run's start. |
| A draft for the tag is left | Follow [gh release create stopped part way](#gh-release-create-stopped-part-way), then rerun the failed jobs. |
| A repository or environment setting, such as the `github-release` environment or a token permission | A maintainer fixes the setting. Then rerun the failed jobs, on the operator's go-ahead. |
| A bug in `github-release.yml`, `scripts/package-release.sh`, `scripts/test-release-packages.sh` or the `publish-github` job | A rerun runs the same files from the tag. Dispatching `github-release.yml` with this run's ID fails its guard, because this run's conclusion is `failure`. Use the branch run below. |

For a bug at the tag, the only path that passes the guard is a successful `release.yml` run from a branch at the tag commit. Each step needs the operator's go-ahead, and a maintainer does the writes:

1. Fix the bug on `main` with a pull request.
2. Push a branch at the tag commit: `git push origin "vX.Y.Z^{commit}:refs/heads/github-release-X.Y.Z"`.
3. Dispatch `release.yml` from that branch: `gh workflow run release.yml --repo AWS-Continuum/continuum-supply-chain-firewall --ref github-release-X.Y.Z`. Like Step 8's run, it builds, tests and packages, and publishes nothing. Wait until it succeeds.
4. Dispatch the fixed `github-release.yml` from `main` with that run: `gh workflow run github-release.yml --repo AWS-Continuum/continuum-supply-chain-firewall --ref main -f tag=vX.Y.Z -f build-run-id=<branch-run-id>`. A reviewer approves `github-release`.
5. Run `set_state github_release_run_id <dispatched run ID>` and `set_state last_step 14` as one script with the preamble, then continue at Step 15. The tag's release run stays failed. Say so in the final report, with the dispatched run's link.
6. Delete the branch.

The archives then hold executables that the branch run rebuilt, not the ones inside the registry packages. No file pins the Rust toolchain. `build.yml` installs the current `stable` for macOS and Windows, and `scripts/build.sh` builds the Linux targets in the floating `rust:alpine` image. The rebuilt executables can differ from the published ones. Their provenance names `github-release.yml` at `main`, not at the tag.

### gh release create stopped part way

With files to upload, `gh release create` first creates the release as a draft, uploads the files, then publishes the draft. If an upload or the publish fails, gh deletes the draft. A draft is left only when gh stops first, for example at the job's 15-minute timeout, on a cancel or a lost runner, or when the delete fails with `cleaning up draft failed`. `gh release view` finds drafts by their tag, and the guard in `github-release.yml` then fails every rerun with `a release for vX.Y.Z already exists`.

A maintainer deletes the draft with `gh release delete vX.Y.Z --repo AWS-Continuum/continuum-supply-chain-firewall`, without `--cleanup-tag`, which keeps the tag. Then rerun the failed jobs, on the operator's go-ahead. The attest step runs again on the rerun and records a second attestation for the same files.

### A GitHub release for the tag already exists

`release-version` fails with `a GitHub release for vX.Y.Z already exists`. Nothing was published, because every publish job needs `release-version`. Step 4 checked for a release before the bump, and someone created one since.

1. Show the operator the release: `gh release view vX.Y.Z --repo AWS-Continuum/continuum-supply-chain-firewall --json name,isDraft,author,createdAt,url`.
2. A maintainer decides whether to delete it, with `gh release delete vX.Y.Z --repo AWS-Continuum/continuum-supply-chain-firewall` and without `--cleanup-tag`.
3. When the release is gone, rerun the failed jobs: `gh run rerun <run> --repo AWS-Continuum/continuum-supply-chain-firewall --failed`, on the operator's go-ahead. GitHub also reruns the jobs that depend on `release-version`, and every environment asks for approval again. Then go back to Step 14. Don't dispatch a second run from the tag, because Step 13 refuses one.

`release-version`'s token can only read the repository and may not see drafts. A draft for the tag can pass `release-version` and stop `publish-github` after every registry has published. Step 4 checks for drafts for that reason.

### Tag doesn't match the version

`release-version` fails with `tag vX.Y.Z doesn't match version A.B.C in Cargo.toml`. Nothing was published, because every publish job needs `release-version`. Step 12 checks the version before it tags. This error means someone pushed the tag another way, onto the wrong commit. A maintainer deletes the tag. Then run `set_state tag ""`, `set_state release_run_id ""` and `set_state last_step 11` as one script with the preamble, and go back to Step 12.

### Trusted publisher rejected

Each registry matches the run against the trusted publisher saved for the package. Check these fields on the registry's settings page:

| Registry | Fields that must match |
| --- | --- |
| PyPI | Owner `AWS-Continuum`, repository `continuum-supply-chain-firewall`, workflow `release.yml`, environment `pypi` |
| npm | Organization `AWS-Continuum`, repository `continuum-supply-chain-firewall`, workflow `release.yml`, environment `npm`. `repository.url` in `npm/package.json` must match the GitHub repository. The trusted publisher's allowed actions must include `npm publish`. |
| crates.io | Repository owner `AWS-Continuum`, repository `continuum-supply-chain-firewall`, workflow `release.yml`, environment `crates` |
| RubyGems | Repository owner `AWS-Continuum`, repository `continuum-supply-chain-firewall`, workflow `release.yml`, environment `rubygems` |

A renamed workflow file or environment breaks all four. After the fix, rerun the failed jobs.

### npm trusted publisher expiry

npm requires a new trusted publisher configuration to complete its first successful publish within 2 days. That publish validates it and binds it to the repository's immutable identity. An unvalidated configuration expires and can't be used or edited. The rule doesn't apply after the first successful OIDC publish. 1.0.1 was that publish on 2026-12-01. It applies again only when someone creates a new configuration, for example after a workflow rename, since an existing one can't be changed. Then the next release must publish to npm within 2 days of the change.

### AssumeRoleWithWebIdentity fails

The build, package and Linux test jobs log in to ECR Public with an AWS role through OIDC. The publish jobs don't use AWS. The repository uses GitHub's immutable OIDC subject. Read its prefix with:

```bash
gh api repos/AWS-Continuum/continuum-supply-chain-firewall/actions/oidc/customization/sub
```

A run from tag `v1.0.2` sends `<prefix>:ref:refs/tags/v1.0.2`. A trust policy written for `repo:AWS-Continuum/continuum-supply-chain-firewall:...` never matches. A maintainer with AWS access checks the role's trust policy.

### SLES package installs fail

SUSE's repositories sometimes fail a job before any test runs. Seen so far:

- `Signature verification failed for file 'repomd.xml'`, then `No provider of 'nodejs22' found`
- `Download (curl) error`
- `File '<package>.rpm' not found on medium`, then `FAIL installing the package managers`

The SLES installs in `scripts/test-e2e-linux.sh` and `scripts/test-linux-packages.sh` try 5 times and wait 1, 2, 4 and 8 minutes between tries. A job that still fails takes about 16 minutes. Rerun the failed jobs later. These jobs are `e2e sles on <runner>` in `e2e-linux`, and the Linux `test on <runner>` jobs that test the npm package in `npm.yml` and `published.yml`.

To check a failed job, take the job ID from the end of its URL and search its log. A match on one of these lines, with no test failures in the log, is this case:

```bash
gh api "repos/AWS-Continuum/continuum-supply-chain-firewall/actions/jobs/<job-id>/logs" \
  | grep -E "Signature verification failed|No provider of|Download \(curl\) error|not found on medium|FAIL installing the package managers"
```

### Step 5 or Step 7 stopped part way

A rerun of either step stops instead of repeating cleanly. Step 5 fails with `the working tree isn't clean`, or because `release-<new_version>` already exists locally. Step 7 fails at `git commit` with `nothing to commit` when an earlier attempt made the commit but didn't push it. Show the operator `git status --short`, `git log -1 --oneline` and `git ls-remote --heads origin "release-$V"`, and change nothing without their go-ahead.

- If the branch isn't on origin, nothing has left the machine. On the operator's go-ahead, run `git switch --discard-changes --detach origin/main`, then `git branch -D "release-$V"` if the branch exists, then run Step 5 again.
- If the branch is on origin, a human finishes or cleans up the push and the pull request, as Step 7's constraints say.

### Local end-to-end tests fail or hang before installing anything

The tests in `tests/e2e/` start the real `npm`, `pip`, `cargo`, `gem`, `go` and `mvn`. A broken one on `PATH` fails or hangs its tests, for example a version-manager shim that prints `command not found`. Find broken tools with:

```bash
for pm in npm npx pip pip3 cargo gem go mvn; do
  printf '%s: ' "$pm"
  if [ "$pm" = go ]; then go version; else "$pm" --version; fi 2>&1 | head -n 1 || true
done
```

A line that says `command not found` or names another tool's error is broken. Fix it in the environment that starts Step 6's script, not in the preamble, which stays unchanged. On one machine npm tests also hung until `TMPDIR` pointed at a directory under `target/`. For example:

```bash
mkdir -p "<repo_dir>/target/e2e-tmp"
PATH="<directory with working package managers>:$PATH" TMPDIR="<repo_dir>/target/e2e-tmp" bash "<step-6-script>"
```

Then run Step 6 again, once. If the tests still fail or hang, stop and report, as Step 6's constraints say. CI runs the same tests in `e2e` and `e2e-linux` on every push, and Step 9 requires them.

### A registry doesn't show the version yet

Wait 5 minutes and run Step 15's registry block again. The npm website blocks scripted requests. Use the registry API in Step 15, not the website.

## Open decisions

These need a maintainer. The steps above describe today's behavior.

1. **Tag trigger.** `release.yml` has only `workflow_dispatch`. Keep the manual dispatch from the tag (Step 13), or add `push: tags: ["v*"]`. With the trigger, any `v*` tag push would start a run that asks reviewers to publish.
2. **Protect release tags.** No ruleset covers `refs/tags/v*`. Anyone with push access can create, move or delete a release tag. A tag ruleset would stop that.
3. **Require reviews on main.** `main` has no classic protection. Its only branch ruleset asks for an automated code review and requires no approval or status check. PR #31 merged without an approving review. Step 10 is the only control today.
4. **Environment settings.** All five environments allow deploys from any ref, allow the person who started the run to approve it, and let admins bypass. Limiting them to `v*` tags would back up `release-version`. `github-release` must also accept the ref that `github-release.yml` is dispatched from, such as `main`, for a backfill or the recovery in [publish-github failed](#publish-github-failed).
5. **Backfill past releases.** v1.0.0 and v1.0.1 have no release. The only release is a draft pre-release named `cscf 0.1.0 (867661f)`, on tag `v0.1.0-867661f`. Decide whether to backfill, and whether to delete the draft. v1.0.1 can be backfilled by dispatching `github-release.yml` with tag `v1.0.1` and build run `46696601103`. That run is a successful `release.yml` run of `f07e26b`, the commit `v1.0.1` points at. Its six `cscf-*` artifacts expire on 2027-03-01 at 16:53 UTC. v1.0.0 can't be backfilled that way, because its release run `46689911379` failed and the guard refuses it. It would need a new branch run at `af25c39`, which rebuilds the executables.
6. **Signatures for the release archives.** The archives are published with `SHA256SUMS` and GitHub build provenance, signed through Sigstore. Decide whether that is enough, or whether the release also needs a separate signature file for each archive.
7. **Test the gems after publishing.** `published.yml` covers npm, the wheels and the crate. Adding the gems, as `gem.yml` does with `scripts/test-gems.sh`, would replace the local check in Step 17.
8. **Tag type.** v1.0.0 is an annotated tag and v1.0.1 is a lightweight tag. Step 12 creates annotated tags. Signed tags aren't used.
9. **Pre-releases.** The packaging scripts accept versions such as `1.2.3-rc.1`, but `release.yml` runs `npm publish` without `--tag`. How a pre-release would be tagged on npm is untested. `github-release.yml` marks a tag with a suffix as a GitHub pre-release. Step 1 accepts only `X.Y.Z`.
10. **Signing the executables.** The packages ship unsigned macOS and Windows executables, and the GitHub Release archives hold the same ones. Decide whether to sign them.
11. **Recovering a failed publish-github.** When `publish-github` fails because of a bug at the tag, the tag's release run concludes `failure`, and `github-release.yml`'s guard refuses it. The only path left is a branch run at the tag commit, which rebuilds the executables with a Rust toolchain that no file pins. Those can differ from the executables in the registry packages. Options include letting the guard accept a run whose build, package and test jobs succeeded, or pinning the toolchain.
12. **First run of the GitHub Release job.** A branch run skips `publish-github`. `github-release.yml`, `scripts/package-release.sh` and `scripts/test-release-packages.sh` will first run in a release, after all four registries have published. A failure there takes the slow path in [publish-github failed](#publish-github-failed). Backfilling v1.0.1 first (item 5) would run them where a failure blocks nothing else. Running the two scripts in `package.yml` could let every branch run cover them.
