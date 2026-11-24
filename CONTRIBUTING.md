# Contributing Guidelines

We welcome bug reports, feature requests, and pull requests. Please read this
document before you open one.

## Reporting bugs and feature requests

Use the [GitHub issue tracker](https://github.com/AWS-Continuum/continuum-supply-chain-firewall/issues).
Check open and recently closed issues first. For a bug, include:

- The `cscf --version` output, your operating system, and the package manager
  and version you wrapped.
- The command you ran and its output with `--debug`.
- Steps that reproduce the problem.

Don't report security issues in a public issue. See
[Security issue notifications](#security-issue-notifications).

## Contributing through pull requests

Before you start, make sure that:

1. You're working against the latest `main` branch.
2. No open or recently merged pull request already addresses the problem.
3. You've opened an issue to discuss any significant change.

Then:

1. Fork the repository and make a focused change. Don't reformat unrelated
   code.
2. Run the checks in [Build and test](#build-and-test).
3. Commit with a clear, imperative subject line, and open a pull request.
4. Watch the CI results on the pull request and respond to review.

## Build and test

Install a current stable Rust toolchain, then:

```console
$ rustup component add clippy rustfmt
$ cargo build --locked
$ cargo test --locked
$ cargo clippy --locked --all-targets -- -D warnings
$ cargo fmt --check
```

CI runs the same checks on Linux and macOS, runs the end-to-end tests in each
supported Linux distro's container, and scans every commit with git-secrets'
AWS patterns. The live decision service tests (`tests/decision_api.rs` and the
live tests in `tests/e2e_npm.rs`) run only when you set
`CSCF_RUN_DECISION_API_TESTS=1` with AWS credentials and a Region. The AWS SDK
picks the endpoint unless `AWS_ENDPOINT_URL_CONTINUUM` names another.

A change to a package manager adapter in `src/pm/` needs an end-to-end test in
`tests/e2e_<manager>.rs`. [AGENTS.md](AGENTS.md) lists what it must cover.

## Secrets

Install [git-secrets](https://github.com/awslabs/git-secrets) to catch an AWS
key before you commit it:

```console
$ git secrets --install
$ git secrets --register-aws
```

If the scan finds a real key, deactivate it in AWS first. Deleting it in a
later commit doesn't remove it from the history. For a false positive, add a
regular expression that matches the line to `.gitallowed`.

## Dependencies and licenses

Add a dependency to `Cargo.toml` with a deliberate version bound, and commit
the `Cargo.lock` change with it. When `Cargo.lock` or the targets in
`.github/workflows/build.yml` change, run `scripts/check-licenses.py --write`
and commit its changes to `docs/licenses/` and `THIRD-PARTY-LICENSES`. The
check fails when a crate's license isn't in the script's `APPROVED` table, or
when a crate has no license file. [docs/licenses/upstream](docs/licenses/upstream/README.md)
explains how to fix the second case.

## Release builds and packages

`scripts/build.sh <rust-target>` writes a release executable and its checksum
to `dist/cscf-<rust-target>/`. Linux targets build in Docker; macOS and Windows
targets build with the host's Cargo.

```console
$ scripts/build.sh x86_64-unknown-linux-musl
```

`scripts/package-deb.sh`, `package-rpm.sh`, `package-npm.sh`,
`package-wheel.sh`, and `package-gem.sh` turn `dist/` into packages in Docker.
`package-pkg.sh` needs macOS. `scripts/test-linux-packages.sh` installs the
Linux packages in each supported distro's container and skips any package type
missing from the directory. `scripts/test-gems.sh` does the same for gems.

```console
$ scripts/package-deb.sh dist dist/packages
$ scripts/test-linux-packages.sh dist/packages
```

## Code of Conduct

This project has adopted the [Amazon Open Source Code of Conduct](https://aws.github.io/code-of-conduct).
For more information see the [Code of Conduct FAQ](https://aws.github.io/code-of-conduct-faq) or contact
opensource-codeofconduct@amazon.com with any additional questions or comments.

## Security issue notifications

If you discover a potential security issue in this project, notify AWS/Amazon
Security through the [vulnerability reporting page](https://aws.amazon.com/security/vulnerability-reporting/).
Please don't create a public GitHub issue.

## Licensing

See the [LICENSE](LICENSE) file for this project's licensing. We will ask you
to confirm the licensing of your contribution.
