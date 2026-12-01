# AGENTS.md

## Project overview

Continuum For Software Supply Chain provides package blocking through Continuum
Supply Chain Firewall, a Rust CLI named `cscf`. It wraps a package-manager
install, checks each downloaded package against the AWS supply chain decision
service, and blocks the ones it denies. The crate is
`continuum-supply-chain-firewall`.

- `src/main.rs` runs one install: parse arguments, pick an adapter, start an
  inspection session, launch the package manager, report the result.
- `src/pm/<manager>.rs` holds one adapter per package manager. Each owns its
  executable names, interception method, child configuration, and conversion
  of download requests to pURLs. `src/pm.rs` registers them.
- `src/proxy/` holds the two inspection backends: the TLS-intercepting proxy
  and the registry facade.
- `src/decision.rs` calls the decision service through the generated client in
  `src/decision/client`. Don't edit that module; change `codegen/model` and run
  `scripts/generate-decision-client.sh`. Its lint allowances come from that
  script, and are the only `#[allow(...)]` the code style below permits.

Use "Continuum For Software Supply Chain" in titles and opening sentences. Use
"Continuum Supply Chain Firewall" when naming the firewall, and `cscf` for its
command.

## Supported package managers

`src/pm.rs` is the source of truth for supported package managers. Keep this
map and the related E2E tests aligned with it.

| Package manager | E2E test | Platform |
| --- | --- | --- |
| `npm`/`npx` | `tests/e2e/npm.rs` | All supported platforms |
| `pip`/`pip3` | `tests/e2e/pip.rs` | All supported platforms |
| `cargo` | `tests/e2e/cargo.rs` | All supported platforms |
| `gem` | `tests/e2e/gem.rs` | All supported platforms |
| `go` | `tests/e2e/go.rs` | All supported platforms |
| `mvn`/`mvnw` | `tests/e2e/maven.rs` | All supported platforms |
| `dotnet` | `tests/e2e/nuget.rs` | Linux only |

## Build and test commands

```bash
cargo build --locked
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --check
```

All four must pass before a commit. When `Cargo.lock` or the targets in
`.github/workflows/build.yml` change, also run `scripts/check-licenses.py
--write` and commit its changes to `docs/licenses/` and `THIRD-PARTY-LICENSES`.

## Documentation and distribution

- Keep `README.md` focused on customer use. Use public package names and never
  temporary test-registry names, registry URLs, or test versions.
- Put adapter-only environment variables in comments near the module that reads
  them. Mention only user-relevant configuration in `README.md`.
- Document customer-visible behavior when it changes: supported managers, exit
  codes, credential needs, throttling, private registries, and cached packages.
- Package metadata belongs with its format: `Cargo.toml`, `npm/package.json`,
  `scripts/make-wheel.py`, and `scripts/make-gem.rb`.
- Do not create releases, tags, or publish packages without explicit user
  direction.

## Code style

- Lint levels live in the `[lints]` table of `Cargo.toml`. Fix warnings; don't
  add `#[allow(...)]` to silence them. `unsafe_code` is denied.
- `missing_docs` is on. Every public item and every crate root, including
  integration-test files, needs a doc comment. Make it one line stating the
  item's purpose.
- Prefer names that explain the code over comments. Comment only a non-obvious
  why: an invariant, a workaround, a spec quirk. Don't describe expected or
  default behavior, and don't reference tickets, people, or internal context.
  Cite a spec only when the rule is non-obvious and load-bearing.
- Reach for `std` first, then the AWS SDK, then a targeted crate. Don't add a
  crate for one small function.
- Let the AWS SDK handle credentials, region, endpoint resolution
  (`AWS_ENDPOINT_URL_*`), SigV4 signing, and response parsing. Don't hand-roll
  any of them.
- An adapter configures only the child process, through its environment,
  arguments, and files in its per-run `LaunchWorkspace`. Never change the
  user's shell, global package-manager configuration, or system trust store.
- Pull container images from ECR Public (`public.ecr.aws`) through
  `scripts/docker-pull.sh`, not from Docker Hub.
- Start every new source file, script and workflow with the two license header
  lines the existing files have (the Amazon copyright line and
  `SPDX-License-Identifier: Apache-2.0`), after the shebang line if there is
  one.

## Testing instructions

A new or changed adapter ships with `tests/e2e/<manager>.rs`, a module of the
one `e2e` test binary (`tests/e2e/main.rs`), which runs the real package manager through the `cscf` binary against the mock decision
service in `tests/common/mod.rs`:

- An allow case: the install succeeds, the package is on disk, and stderr names
  it by pURL.
- A block case: the run exits non-zero, names the package by pURL, and installs
  nothing.
- Every environment variable the adapter reads, tested unset and set. The
  harness clears the child environment; keep it that way.
- Use `skip_or_fail_missing_tool` and `skip_or_fail_unreachable_registry`, so
  local runs skip and `CI=1` fails.
- Pin cache and repository paths. Some tools ignore `$HOME` and would use a
  warm cache.

Revert the fix and confirm the new test fails before committing.

Validate pURLs against the external
[purl-spec type definitions](https://github.com/package-url/purl-spec/tree/main/docs/types/definitions),
never against strings already in this repository. Include the definition's
example pURLs verbatim and cite its URL in the test.

The live decision service tests run only with `CSCF_RUN_DECISION_API_TESTS=1`
and need AWS credentials and a Region. The AWS SDK picks the endpoint unless
`AWS_ENDPOINT_URL_CONTINUUM` names another.

## Change coverage

- An adapter change needs its matching test from the supported-manager map.
- Proxy and verdict behavior needs relevant fail-open or throttle coverage in
  `tests/e2e/fail_open.rs` and `tests/e2e/throttle.rs`.
- A decision-client change starts in `codegen/model`. Regenerate the client,
  then run the full build and test loop.
- A package-format change needs its package script and the matching package test
  script under `scripts/`.
- A README-only change needs `git diff --check`. Run the full loop before a
  commit.

## Commit and pull request guidelines

- Branch off the latest default branch. Keep each commit to one change that
  passes the full build and test loop on its own.
- Write the commit subject in the imperative mood, as one line.
- Update `README.md` when a change affects users: commands, options,
  configuration, exit codes, or limitations.

## Security considerations

- Never commit credentials. CI scans every commit with git-secrets' AWS
  patterns.
- The interception CA is generated per run under `~/.cscf/` and trusted only by
  the child process. Don't persist it or add it to a shared trust store.
