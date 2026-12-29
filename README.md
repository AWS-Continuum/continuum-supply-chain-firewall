# Continuum For Software Supply Chain

[![ci](https://github.com/AWS-Continuum/continuum-supply-chain-firewall/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/AWS-Continuum/continuum-supply-chain-firewall/actions/workflows/ci.yml)
[![npm](https://img.shields.io/npm/v/@aws-continuum/continuum-supply-chain-firewall)](https://www.npmjs.com/package/@aws-continuum/continuum-supply-chain-firewall)
[![PyPI](https://img.shields.io/pypi/v/aws-continuum-supply-chain-firewall)](https://pypi.org/project/aws-continuum-supply-chain-firewall/)
[![crates.io](https://img.shields.io/crates/v/continuum-supply-chain-firewall)](https://crates.io/crates/continuum-supply-chain-firewall)
[![RubyGems](https://img.shields.io/gem/v/continuum-supply-chain-firewall)](https://rubygems.org/gems/continuum-supply-chain-firewall)

Continuum For Software Supply Chain blocks malicious packages at install time.
Its command-line tool, Continuum Supply Chain Firewall (`cscf`), runs the
package-manager command you already use. As the package manager downloads each
package, `cscf` asks the AWS supply chain decision service, the hosted
Continuum backend, whether to allow it. The service checks the package against
the AWS baseline of known malicious packages and your custom policy, and `cscf`
stops any package the service denies. Exceptions let one package skip chosen
rules.

`cscf` is the open-source client for that service. It has no block list or
policy of its own, so it needs AWS credentials with access to the decision
service. By default it fails open: a package it can't get a verdict for still
installs, and `cscf` returns with exit code `3`. See [Fail open by default](#fail-open-by-default).

## How to use it

Put `cscf` before a supported package-manager command.

```bash
cscf npm install express
cscf pip install -r requirements.txt
cscf cargo build
```

## Supported package managers and platforms

| Package manager | Commands | Platforms |
| --- | --- | --- |
| npm | `npm`, `npx` | All supported platforms |
| pip | `pip`, `pip3`, and versioned names such as `pip3.12` | All supported platforms |
| Cargo | `cargo` | All supported platforms |
| RubyGems | `gem` | All supported platforms |
| Go modules | `go` | All supported platforms |
| Maven | `mvn`, `mvnw` | All supported platforms |
| NuGet | `dotnet` | Linux only |

| Operating system | Architectures |
| --- | --- |
| Linux | x86_64, arm64 |
| macOS | x86_64, arm64 |
| Windows | x86_64, arm64 |

## Prerequisites

| You need | Why |
| --- | --- |
| A [supported package manager](#supported-package-managers-and-platforms) | `cscf` runs your package manager. It does not replace it. |
| AWS credentials that can call the decision service | Each package check is a signed AWS request made with your identity. See [Configure AWS access](#configure-aws-access). |
| An AWS Region | Each package check is signed for your Region. See [Configure AWS access](#configure-aws-access). |

## Install

Install `cscf` from your preferred public package registry.

```bash
npm install -g @aws-continuum/continuum-supply-chain-firewall
pip install aws-continuum-supply-chain-firewall
cargo install continuum-supply-chain-firewall
gem install continuum-supply-chain-firewall
```

Confirm the install:

```bash
cscf --version
```

## Configure AWS access

`cscf` asks the decision service about each package with your AWS
credentials, so the identity it runs as must be allowed to call
`continuum:CreatePackageDecision`. For example:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": "continuum:CreatePackageDecision",
      "Resource": "*"
    }
  ]
}
```

To create this policy and attach it to a user or role, see
[Define custom IAM permissions with customer managed policies](https://docs.aws.amazon.com/IAM/latest/UserGuide/access_policies_create.html)
in the IAM User Guide.

`cscf` also needs an AWS Region. Set `AWS_REGION`, or `region` in your AWS
config file.

## Usage

Put `cscf` before a package-manager command. Arguments after the manager pass
through unchanged.

```bash
cscf pip install --user requests
```

At the end of a run, `cscf` lists blocked packages, unverified packages, and
packages an audit-mode policy would block once enforced.

Run `cscf --help` for every option.

### Fail open by default

When `cscf` can't get a verdict for a package, it lets the package install,
lists it as unverified, and returns with exit code `3`. This happens when:

- the decision service is unreachable or returns an error,
- a lookup, including retries, takes longer than 30 seconds, or
- the decision service still throttles the lookup after five attempts.

Set `CSCF_FAIL_CLOSED=1` to block these packages instead. Any value other than
empty, `0`, `false`, `no`, or `off` turns it on. Use it where an unverified
package must not install, such as in CI.

```bash
CSCF_FAIL_CLOSED=1 cscf npm install express
```

Three cases don't depend on `CSCF_FAIL_CLOSED`:

- Authentication failures always block. If your AWS credentials are missing,
  expired, or rejected, `cscf` blocks every package and returns with exit code
  `1`.
- A missing AWS Region always blocks. If no Region is configured, `cscf` blocks
  every package and returns with exit code `1`. A command that downloads no
  package, such as `npm --version` or `npm test`, still runs.
- A download that `cscf` doesn't recognize as a package passes through without
  a verdict. When it looks like a package archive, `cscf` returns with exit
  code `3`. This is best effort: some downloads, such as GitHub dependencies,
  pass without a warning.

### Exit codes

| Exit code | Meaning |
| --- | --- |
| `0` | The install succeeded and every package was checked. Audit-mode findings do not fail the run. |
| `1` | `cscf` blocked a package, could not start inspection, or its inspection proxy failed. |
| `3` | The install succeeded, but `cscf` did not get a verdict for at least one package. |
| `130`, `143` | The run stopped with Ctrl-C (`130`) or `SIGTERM` (`143`). `cscf` passes `SIGTERM` to the package manager and removes its run files. |
| Other | The package manager failed. `cscf` passes through its exit code. |

### Proxies

`cscf` sends the package manager through its own local proxy and reaches the
registry through `HTTPS_PROXY` and `NO_PROXY`, so set your network's proxy
there. `cscf` doesn't support proxy settings in the package manager's own
configuration. When it finds one, it stops before the install and returns
with exit code `1`:

| Package manager | Proxy settings `cscf` stops on |
| --- | --- |
| npm | `https-proxy` or `proxy`, or `noproxy` together with `strict-ssl`, in an npmrc file or an `npm_config_` environment variable |
| pip | `proxy` in pip's configuration files, or `PIP_PROXY` |
| Cargo | `http.proxy` in a Cargo configuration file, `CARGO_HTTP_PROXY`, or `http.proxy` in git's global configuration |

## Troubleshooting

### Exit code `3`: a package installed without a verdict

The decision service did not answer, or `cscf` could not recognize a download as
a package. Check your network, AWS region, and AWS endpoint, then run the
command again. Use `CSCF_FAIL_CLOSED=1` when an unverified package must not
install.

### Exit code `1`: `cscf` could not complete the run

A policy may have blocked a package. An authentication error usually means your
AWS credentials are missing, expired, or lack decision-service access. Configure
or refresh your AWS credentials, then run the command again. If `cscf` says no
Region is configured, set `AWS_REGION`, or `region` in your AWS config file.

If `cscf` says it doesn't support a proxy setting in the package manager's own
configuration, remove that setting and set `HTTPS_PROXY` or `NO_PROXY` instead.
See [Proxies](#proxies).

## Limitations

`cscf` aims to avoid unnecessarily breaking developer workflows. Some private
registry layouts may not be recognized. Those packages install unblocked, and
`cscf` returns with exit code `3`.

Under heavy use, the decision service may throttle requests. `cscf` tries a
throttled lookup up to five times, so an install can pause while it waits.

Packages already in a local cache do not pass through `cscf`. They are not
verified. This includes a package that `npx` finds in the project or in its own
cache and runs without downloading.

With RubyGems older than 3.3, such as the one in macOS's built-in Ruby, `cscf`
works out each gem's name from the download's file name, which can be wrong for
some names that contain a version number.

npm, pip and Cargo dependencies installed from a Git repository are not verified.
Their registry dependencies are.

`cscf` gives Maven its proxy through Maven's global settings file, which
replaces the Maven installation's `conf/settings.xml` for the run. Mirrors,
servers, and other settings there don't apply. Put them in
`~/.m2/settings.xml`, which `cscf` keeps.

## Security

See [SECURITY.md](SECURITY.md) to report a security issue.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

This project is licensed under the Apache-2.0 License. [THIRD-PARTY-LICENSES](THIRD-PARTY-LICENSES)
has the license texts of the crates in the release builds, and
[docs/licenses](docs/licenses/) lists every third-party dependency's license.
