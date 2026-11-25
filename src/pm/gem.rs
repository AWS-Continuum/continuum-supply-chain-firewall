// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! RubyGems (`gem`) adapter: TLS interception for `.gem` downloads.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use crate::cli::PkgRequest;
use crate::pm::{
    EnvVar, InterceptionKind, InterceptionMode, LaunchWorkspace, PackageManager, PreparationError,
    PreparedLaunch, env_var, path_to_env_value, standard_proxy_environment,
};
use crate::purl::Purl;

const GEMRC_FILE: &str = "gemrc";
const MACOS_SYSTEM_RUBY_SHEBANG: &[u8] = b"#!/System/Library/Frameworks/Ruby.framework/";

/// The adapter for the RubyGems package manager.
#[derive(Debug)]
pub(super) struct Gem;

impl PackageManager for Gem {
    fn id(&self) -> &'static str {
        "gem"
    }

    fn matches(&self, executable: &str) -> bool {
        executable == "gem"
    }

    fn preferred_interception(&self) -> InterceptionKind {
        InterceptionKind::TlsProxy
    }

    fn supported_interceptions(&self) -> &'static [InterceptionKind] {
        &[InterceptionKind::TlsProxy]
    }

    fn prepare_launch(
        &self,
        request: &PkgRequest,
        interception: Option<&InterceptionMode>,
        workspace: &mut LaunchWorkspace,
    ) -> Result<PreparedLaunch, PreparationError> {
        let mut launch = PreparedLaunch::from_request(request);
        match interception {
            None => Ok(launch),
            Some(InterceptionMode::TlsProxy {
                proxy_address,
                ca_certificate_path,
            }) => {
                launch.environment = tls_environment(proxy_address, ca_certificate_path);
                // macOS's built-in Ruby uses LibreSSL, which ignores SSL_CERT_FILE. Its
                // RubyGems 3.0 merges GEMRC over ~/.gemrc; newer RubyGems read GEMRC
                // instead of ~/.gemrc, so other Rubies keep using SSL_CERT_FILE alone.
                if runs_macos_system_ruby(&request.tool) && !is_sources_command(&request.args) {
                    let gemrc =
                        workspace.write_file(GEMRC_FILE, gemrc_trusting(ca_certificate_path))?;
                    launch.environment.push(env_var(
                        "GEMRC",
                        gemrc_list(std::env::var_os("GEMRC"), &gemrc),
                    ));
                }
                Ok(launch)
            }
            Some(InterceptionMode::RegistryProxy { .. }) => {
                Err(PreparationError::UnsupportedInterception(
                    "gem does not support registry-proxy interception".to_string(),
                ))
            }
        }
    }

    fn recognize_artifact(&self, request_path: &str) -> Option<Purl> {
        INDEXED_NAMES.recognize(request_path)
    }
}

/// The gem names this run looked up in the registry's compact index.
static INDEXED_NAMES: IndexedNames = IndexedNames::new();

/// Gem names from compact index requests (`/info/<name>`). RubyGems 3.3 and
/// later request each gem's exact name there before downloading it, so a
/// download is split at the name rather than guessed from its file name.
/// Older RubyGems, such as macOS's built-in Ruby, never request it.
struct IndexedNames(Mutex<BTreeSet<String>>);

impl IndexedNames {
    const fn new() -> Self {
        Self(Mutex::new(BTreeSet::new()))
    }

    /// Keep the name of a compact index request, or return a download's pURL.
    fn recognize(&self, request_path: &str) -> Option<Purl> {
        let mut names = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(name) = info_request(request_path) {
            names.insert(name.to_string());
            return None;
        }
        let (name, version) = gem_download(request_path, &names)?;
        Some(Purl::from_raw(format!("pkg:gem/{name}@{version}")))
    }
}

/// Build RubyGems' child-only TLS configuration.
///
/// `standard_proxy_environment` routes HTTPS through the local interceptor and
/// clears inherited `NO_PROXY` so nothing bypasses inspection.
fn tls_environment(proxy_address: &str, ca_certificate_path: &std::path::Path) -> Vec<EnvVar> {
    const SSL_CERT_FILE_ENV: &str = "SSL_CERT_FILE";

    let mut environment = standard_proxy_environment(proxy_address);
    environment.push(env_var(
        SSL_CERT_FILE_ENV,
        path_to_env_value(ca_certificate_path),
    ));
    environment
}

/// Whether `tool` resolves to a launcher for macOS's built-in Ruby.
fn runs_macos_system_ruby(tool: &str) -> bool {
    let Ok(path) = crate::runner::resolve_program(OsStr::new(tool)) else {
        return false;
    };
    let mut head = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            file.take(MACOS_SYSTEM_RUBY_SHEBANG.len() as u64)
                .read_to_end(&mut head)
        })
        .is_ok_and(|_| head == MACOS_SYSTEM_RUBY_SHEBANG)
}

/// Whether the arguments run `gem sources`, the one command that saves the
/// merged configuration, per-run CA path included, to `~/.gemrc`. RubyGems
/// accepts any unambiguous prefix of a command name.
fn is_sources_command(args: &[String]) -> bool {
    args.iter()
        .find(|arg| !arg.starts_with('-'))
        .is_some_and(|command| command.len() >= 2 && "sources".starts_with(command.as_str()))
}

/// A gemrc that adds `ca_certificate_path` to the CAs RubyGems trusts.
fn gemrc_trusting(ca_certificate_path: &Path) -> String {
    let path = path_to_env_value(ca_certificate_path)
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("---\n:ssl_ca_cert: \"{path}\"\n")
}

/// `GEMRC` listing `gemrc` after any files the user already lists in it.
fn gemrc_list(existing: Option<OsString>, gemrc: &Path) -> String {
    match existing.filter(|files| !files.is_empty()) {
        Some(files) => format!("{}:{}", files.to_string_lossy(), path_to_env_value(gemrc)),
        None => path_to_env_value(gemrc),
    }
}

/// Extract the gem name and version from a RubyGems `.gem` download request.
///
/// Downloads are served at `/gems/<file>.gem` (`/downloads/` redirects there);
/// the file is `<name>-<version>[-<platform>].gem`. The optional platform is a
/// pURL qualifier, not identity, so it is dropped — as npm and pip drop theirs.
/// The name is the longest of `indexed_names` the file name starts with, and
/// the file name alone decides when none fits.
/// See <https://github.com/package-url/purl-spec/blob/main/docs/types/definitions/gem-definition.md>.
fn gem_download<'a>(
    request_path: &'a str,
    indexed_names: &BTreeSet<String>,
) -> Option<(&'a str, &'a str)> {
    let path = request_path
        .split(['#', '?'])
        .next()
        .unwrap_or(request_path);

    let mut reversed = path.rsplit('/');
    let file = reversed.next()?;
    let parent = reversed.next()?;
    if !matches!(parent, "gems" | "downloads") {
        return None;
    }
    let stem = file.strip_suffix(".gem")?;
    split_at_indexed_name(stem, indexed_names).or_else(|| name_and_version(stem))
}

/// The gem name in a compact index request, `/info/<name>`.
fn info_request(request_path: &str) -> Option<&str> {
    let path = request_path
        .split(['#', '?'])
        .next()
        .unwrap_or(request_path);
    let mut reversed = path.rsplit('/');
    let name = reversed.next()?;
    (reversed.next() == Some("info") && !name.is_empty()).then_some(name)
}

/// Split `<name>-<version>[-<platform>]` at the longest of `indexed_names` that
/// leaves a version and a platform after it. Requiring the platform keeps a
/// shorter indexed name, such as `http` for `http-2-next-1.0.3.gem`, from
/// splitting another gem's file.
fn split_at_indexed_name<'a>(
    stem: &'a str,
    indexed_names: &BTreeSet<String>,
) -> Option<(&'a str, &'a str)> {
    indexed_names
        .iter()
        .filter_map(|name| {
            let rest = stem.strip_prefix(name.as_str())?.strip_prefix('-')?;
            let tokens: Vec<&str> = rest.split('-').collect();
            let (version, platform) = tokens.split_first()?;
            (is_version_token(version) && is_platform(platform))
                .then_some((&stem[..name.len()], *version))
        })
        .max_by_key(|(name, _)| name.len())
}

/// Split `<name>-<version>[-<platform>]` into name and version. The version is
/// the first version token that ends the file name or is followed by a
/// platform, so a version-shaped segment of a name (`net-http-2`,
/// `http-2-next`) stays in the name. If none is (the file name ends in a token
/// no platform shape covers), the older rule decides: the first version token
/// not followed by another version token.
/// See <https://docs.ruby-lang.org/en/master/Gem/Version.html>.
fn name_and_version(stem: &str) -> Option<(&str, &str)> {
    let tokens: Vec<&str> = stem.split('-').collect();
    split_at_version(stem, &tokens, is_platform).or_else(|| {
        split_at_version(stem, &tokens, |rest| {
            rest.first().is_none_or(|next| !is_version_token(next))
        })
    })
}

/// The first split of `stem` at a version token whose following tokens
/// `rest_fits` accepts.
fn split_at_version<'a>(
    stem: &'a str,
    tokens: &[&'a str],
    rest_fits: impl Fn(&[&str]) -> bool,
) -> Option<(&'a str, &'a str)> {
    let mut offset = 0;
    for (index, token) in tokens.iter().enumerate() {
        if index > 0 && is_version_token(token) && rest_fits(&tokens[index + 1..]) {
            let name = &stem[..offset - 1];
            if name.is_empty() {
                return None;
            }
            return Some((name, *token));
        }
        offset += token.len() + 1;
    }
    None
}

/// Whether `tokens` are empty or spell a platform the way `Gem::Platform#to_s`
/// writes one: `[<cpu>-]<os>[-<os version>]` (`java`, `java-1.8`,
/// `x86_64-linux`, `arm64-darwin-23`, `x64-mingw-ucrt`). RubyGems keeps any CPU
/// name, so only the operating system is checked.
fn is_platform(tokens: &[&str]) -> bool {
    match tokens {
        [] => true,
        [os] => is_platform_os(os),
        // Written without a CPU, a platform can still carry an OS version.
        [os, version] if is_platform_os(os) && is_version_token(version) => true,
        [cpu, os] | [cpu, os, _] => !cpu.is_empty() && !is_version_token(cpu) && is_platform_os(os),
        _ => false,
    }
}

/// Whether `token` is an operating system `Gem::Platform` names, with the
/// version suffix it allows on some (`darwin22`, `java1.8`).
fn is_platform_os(token: &str) -> bool {
    const NAMES: &[&str] = &[
        "cygwin",
        // Legacy file names only: Gem::Platform writes jruby as java.
        "jruby",
        "linux",
        "macruby",
        "mingw",
        "mingw32",
        "mswin32",
        "mswin64",
        "netbsdelf",
        "unknown",
        "wasi",
    ];
    const VERSIONED: &[&str] = &[
        "aix", "dalvik", "darwin", "dotnet", "freebsd", "java", "openbsd", "solaris",
    ];
    NAMES.contains(&token)
        || VERSIONED.iter().any(|os| {
            token.strip_prefix(os).is_some_and(|suffix| {
                suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'.')
            })
        })
}

/// Whether `token` is one Gem::Version: a leading digit group then dot-separated
/// alphanumeric groups, e.g. `13.0.6`, `2`, or `7.1.0.beta1`.
fn is_version_token(token: &str) -> bool {
    let mut groups = token.split('.');
    let Some(first) = groups.next() else {
        return false;
    };
    if first.is_empty() || !first.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    groups.all(|group| !group.is_empty() && group.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn value_of<'a>(environment: &'a [EnvVar], name: &str) -> Option<&'a str> {
        environment
            .iter()
            .find(|(variable, _)| variable == name)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn only_matches_gem() {
        assert!(Gem.matches("gem"));
        assert!(!Gem.matches("gems"));
        assert!(!Gem.matches("bundle"));
    }

    #[test]
    fn prefers_and_supports_only_tls() {
        assert_eq!(Gem.preferred_interception(), InterceptionKind::TlsProxy);
        assert_eq!(Gem.supported_interceptions(), &[InterceptionKind::TlsProxy]);
        assert!(
            !Gem.supported_interceptions()
                .contains(&InterceptionKind::RegistryProxy)
        );
    }

    #[test]
    fn tls_proxy_sets_proxy_and_ca() {
        let environment = tls_environment("127.0.0.1:8080", &PathBuf::from("/tmp/cscf-ca.crt"));
        assert_eq!(
            value_of(&environment, "HTTPS_PROXY"),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            value_of(&environment, "SSL_CERT_FILE"),
            Some("/tmp/cscf-ca.crt")
        );
        // The inherited NO_PROXY exclusion list must be cleared, or an ambient
        // `NO_PROXY=*` would route gem around the proxy and skip inspection.
        assert_eq!(value_of(&environment, "NO_PROXY"), Some(""));
        assert_eq!(value_of(&environment, "no_proxy"), Some(""));
    }

    #[test]
    fn registry_mode_is_rejected_defensively() {
        let error = Gem
            .prepare_launch(
                &PkgRequest {
                    tool: "gem".to_string(),
                    args: vec!["install".to_string(), "rake".to_string()],
                    log_level: crate::logging::LogLevel::default(),
                    forced_interception: None,
                },
                Some(&InterceptionMode::RegistryProxy {
                    registry_url: "https://registry.example/".to_string(),
                    ca_certificate_path: None,
                }),
                &mut LaunchWorkspace::new().unwrap(),
            )
            .expect_err("gem must reject registry mode directly as well as through the session");
        assert!(
            error
                .to_string()
                .contains("gem does not support registry-proxy")
        );
    }

    fn launcher(directory: &Path, first_line: &str) -> String {
        let path = directory.join("gem");
        std::fs::write(&path, format!("{first_line}\nputs 'gem'\n")).unwrap();
        path_to_env_value(&path)
    }

    fn prepare_tls(tool: &str, args: &[&str], workspace: &mut LaunchWorkspace) -> PreparedLaunch {
        Gem.prepare_launch(
            &PkgRequest {
                tool: tool.to_string(),
                args: args.iter().map(|arg| arg.to_string()).collect(),
                log_level: crate::logging::LogLevel::default(),
                forced_interception: None,
            },
            Some(&InterceptionMode::TlsProxy {
                proxy_address: "127.0.0.1:8080".to_string(),
                ca_certificate_path: PathBuf::from("/tmp/cscf-ca.crt"),
            }),
            workspace,
        )
        .unwrap()
    }

    #[test]
    fn recognizes_the_macos_system_ruby_launcher() {
        let directory = tempfile::TempDir::new().unwrap();
        let system = launcher(
            directory.path(),
            "#!/System/Library/Frameworks/Ruby.framework/Versions/2.6/usr/bin/ruby",
        );
        assert!(runs_macos_system_ruby(&system));

        let other = tempfile::TempDir::new().unwrap();
        assert!(!runs_macos_system_ruby(&launcher(
            other.path(),
            "#!/opt/homebrew/opt/ruby/bin/ruby"
        )));
        assert!(!runs_macos_system_ruby(&launcher(
            other.path(),
            "#!/usr/bin/env ruby"
        )));
        assert!(!runs_macos_system_ruby(&path_to_env_value(
            &other.path().join("missing-gem")
        )));
    }

    #[test]
    fn the_macos_system_ruby_gets_a_gemrc_trusting_the_ca() {
        let directory = tempfile::TempDir::new().unwrap();
        let system = launcher(
            directory.path(),
            "#!/System/Library/Frameworks/Ruby.framework/Versions/2.6/usr/bin/ruby",
        );
        let mut workspace = LaunchWorkspace::new().unwrap();

        let launch = prepare_tls(&system, &["install", "rake"], &mut workspace);

        let gemrc = workspace.directory().join(GEMRC_FILE);
        assert_eq!(
            value_of(&launch.environment, "GEMRC"),
            Some(gemrc_list(std::env::var_os("GEMRC"), &gemrc).as_str())
        );
        assert_eq!(
            std::fs::read_to_string(&gemrc).unwrap(),
            "---\n:ssl_ca_cert: \"/tmp/cscf-ca.crt\"\n"
        );
        assert_eq!(
            value_of(&launch.environment, "SSL_CERT_FILE"),
            Some("/tmp/cscf-ca.crt")
        );
    }

    #[test]
    fn other_rubies_and_gem_sources_get_no_gemrc() {
        let directory = tempfile::TempDir::new().unwrap();
        let homebrew = launcher(directory.path(), "#!/opt/homebrew/opt/ruby/bin/ruby");
        let mut workspace = LaunchWorkspace::new().unwrap();
        let launch = prepare_tls(&homebrew, &["install", "rake"], &mut workspace);
        assert_eq!(value_of(&launch.environment, "GEMRC"), None);
        assert!(!workspace.directory().join(GEMRC_FILE).exists());

        let system_directory = tempfile::TempDir::new().unwrap();
        let system = launcher(
            system_directory.path(),
            "#!/System/Library/Frameworks/Ruby.framework/Versions/2.6/usr/bin/ruby",
        );
        let mut workspace = LaunchWorkspace::new().unwrap();
        let launch = prepare_tls(
            &system,
            &["sources", "--add", "https://gems.example/"],
            &mut workspace,
        );
        assert_eq!(value_of(&launch.environment, "GEMRC"), None);
        assert!(!workspace.directory().join(GEMRC_FILE).exists());
    }

    #[test]
    fn finds_the_sources_command_by_any_unambiguous_prefix() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert!(is_sources_command(&args(&[
            "sources",
            "--add",
            "https://gems.example/"
        ])));
        assert!(is_sources_command(&args(&[
            "--verbose",
            "source",
            "--remove",
            "x"
        ])));
        assert!(is_sources_command(&args(&["so"])));
        assert!(!is_sources_command(&args(&["s"])));
        assert!(!is_sources_command(&args(&["install", "sources"])));
        assert!(!is_sources_command(&args(&["install", "rake"])));
        assert!(!is_sources_command(&args(&[])));
    }

    #[test]
    fn the_gemrc_list_keeps_the_users_files_first() {
        let ours = PathBuf::from("/tmp/cscf/gemrc");
        assert_eq!(gemrc_list(None, &ours), "/tmp/cscf/gemrc");
        assert_eq!(gemrc_list(Some(OsString::new()), &ours), "/tmp/cscf/gemrc");
        assert_eq!(
            gemrc_list(Some(OsString::from("/a/gemrc:/b/gemrc")), &ours),
            "/a/gemrc:/b/gemrc:/tmp/cscf/gemrc"
        );
    }

    #[test]
    fn the_gemrc_quotes_the_ca_path() {
        assert_eq!(
            gemrc_trusting(Path::new("/tmp/a \"b\"\\c.crt")),
            "---\n:ssl_ca_cert: \"/tmp/a \\\"b\\\"\\\\c.crt\"\n"
        );
    }

    #[test]
    fn recognizes_a_gem_download() {
        assert_eq!(
            Gem.recognize_artifact("/gems/rake-13.0.6.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/rake@13.0.6"
        );
        assert_eq!(
            Gem.recognize_artifact("/downloads/rake-13.0.6.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/rake@13.0.6"
        );
    }

    #[test]
    fn preserves_hyphenated_names() {
        assert_eq!(
            Gem.recognize_artifact("/gems/ruby-advisory-db-check-0.12.4.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/ruby-advisory-db-check@0.12.4"
        );
    }

    #[test]
    fn recognizes_a_name_that_starts_with_a_digit() {
        // A leading digit-bearing name token is not itself a valid version, so
        // the real version is still found; splitting on the first digit-leading
        // token would wrongly yield `pkg:gem/2captcha@...`.
        assert_eq!(
            Gem.recognize_artifact("/gems/2captcha-ruby-1.0.0.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/2captcha-ruby@1.0.0"
        );
    }

    #[test]
    fn drops_the_platform_suffix() {
        // Platform-specific gems carry a trailing platform. It is RubyGems'
        // optional `platform` qualifier (provenance, not identity), which the
        // recognizer does not synthesize, so only the base identity is yielded.
        assert_eq!(
            Gem.recognize_artifact("/gems/nokogiri-1.15.0-x86_64-linux.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/nokogiri@1.15.0"
        );
    }

    #[test]
    fn resolves_a_version_shaped_name_segment() {
        // A bare integer is a valid Gem::Version token, so a name ending in a
        // numeric segment has two version candidates. The real version is the one
        // followed by nothing or by a platform; stopping at the first (`2`) would
        // wrongly yield `pkg:gem/net-http@2`.
        assert_eq!(
            Gem.recognize_artifact("/gems/net-http-2-1.0.0.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/net-http-2@1.0.0"
        );
        assert_eq!(
            Gem.recognize_artifact("/gems/http-2-1.0.2.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/http-2@1.0.2"
        );
    }

    #[test]
    fn drops_a_platform_ending_in_a_number() {
        // A platform can end in a numeric OS token (`...-darwin-23`), itself a
        // valid version token. The true version is the first candidate followed
        // by nothing or by a platform, so the trailing `23` is dropped with the
        // rest of the platform.
        assert_eq!(
            Gem.recognize_artifact("/gems/nokogiri-1.15.0-arm64-darwin-23.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/nokogiri@1.15.0"
        );
    }

    #[test]
    fn keeps_a_version_shaped_segment_followed_by_a_word_in_the_name() {
        // http-2-next is published as http-2-next-<version>.gem. Its `2` is
        // followed by `next`, which is not a platform, so it is part of the name;
        // taking it for the version would check `pkg:gem/http@2` instead.
        assert_eq!(
            Gem.recognize_artifact("/gems/http-2-next-1.0.3.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/http-2-next@1.0.3"
        );
        assert_eq!(
            Gem.recognize_artifact("/gems/http-2-next-1.0.3-java.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/http-2-next@1.0.3"
        );
    }

    #[test]
    fn takes_the_name_from_its_compact_index_request() {
        // The file name alone splits this one at its first version-shaped segment.
        let names = IndexedNames::new();
        assert!(names.recognize("/info/foo-1-linux").is_none());
        for (path, purl) in [
            ("/gems/foo-1-linux-1.0.0.gem", "pkg:gem/foo-1-linux@1.0.0"),
            (
                "/gems/foo-1-linux-1.0.0-x86_64-linux.gem",
                "pkg:gem/foo-1-linux@1.0.0",
            ),
        ] {
            assert_eq!(names.recognize(path).unwrap().as_str(), purl, "{path}");
        }
    }

    #[test]
    fn takes_the_longest_name_requested() {
        let names = IndexedNames::new();
        for name in ["http", "http-2-next", "foo", "foo-1-linux"] {
            assert!(names.recognize(&format!("/info/{name}")).is_none());
        }
        for (path, purl) in [
            (
                "/gems/http-2-next-1.0.3-java.gem",
                "pkg:gem/http-2-next@1.0.3",
            ),
            ("/gems/foo-1-linux-1.0.0.gem", "pkg:gem/foo-1-linux@1.0.0"),
            ("/gems/foo-2.0.0.gem", "pkg:gem/foo@2.0.0"),
        ] {
            assert_eq!(names.recognize(path).unwrap().as_str(), purl, "{path}");
        }
    }

    #[test]
    fn a_download_before_its_compact_index_request_is_split_by_its_file_name() {
        let names = IndexedNames::new();
        assert_eq!(
            names
                .recognize("/gems/foo-1-linux-1.0.0.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/foo@1"
        );
        assert!(names.recognize("/info/foo-1-linux").is_none());
        assert_eq!(
            names
                .recognize("/gems/foo-1-linux-1.0.0.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/foo-1-linux@1.0.0"
        );
    }

    #[test]
    fn the_adapter_keeps_compact_index_names_for_later_downloads() {
        // The adapter keeps its names for the whole process, so no other test
        // may request this one.
        assert!(Gem.recognize_artifact("/info/cscf-test-9-java").is_none());
        assert_eq!(
            Gem.recognize_artifact("/gems/cscf-test-9-java-2.0.0.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/cscf-test-9-java@2.0.0"
        );
    }

    #[test]
    fn drops_the_platforms_rubygems_writes() {
        for (path, purl) in [
            (
                "/gems/nokogiri-1.16.0-x64-mingw-ucrt.gem",
                "pkg:gem/nokogiri@1.16.0",
            ),
            ("/gems/ffi-1.16.3-x86-mingw32.gem", "pkg:gem/ffi@1.16.3"),
            (
                "/gems/sqlite3-1.7.0-aarch64-linux.gem",
                "pkg:gem/sqlite3@1.7.0",
            ),
            (
                "/gems/grpc-1.60.0-x86_64-linux-musl.gem",
                "pkg:gem/grpc@1.60.0",
            ),
            (
                "/gems/sass-embedded-1.69.5-arm-linux-gnueabihf.gem",
                "pkg:gem/sass-embedded@1.69.5",
            ),
            ("/gems/puma-6.4.0-java.gem", "pkg:gem/puma@6.4.0"),
            ("/gems/foo-1.0.0-amd64-freebsd-13.gem", "pkg:gem/foo@1.0.0"),
            ("/gems/foo-1.0.0-jruby.gem", "pkg:gem/foo@1.0.0"),
            ("/gems/foo-1.0.0-universal-java-17.gem", "pkg:gem/foo@1.0.0"),
            ("/gems/foo-1.0.0-x86-mswin32-60.gem", "pkg:gem/foo@1.0.0"),
            ("/gems/foo-1.0.0-x64-mswin64-140.gem", "pkg:gem/foo@1.0.0"),
            ("/gems/foo-1.0.0-ia64-linux.gem", "pkg:gem/foo@1.0.0"),
            ("/gems/foo-1.0.0-x86_64-unknown.gem", "pkg:gem/foo@1.0.0"),
            ("/gems/foo-1.0.0-java-1.8.gem", "pkg:gem/foo@1.0.0"),
            ("/gems/foo-1.0.0-dotnet-2.0.gem", "pkg:gem/foo@1.0.0"),
            ("/gems/foo-1.0.0-darwin-22.gem", "pkg:gem/foo@1.0.0"),
            // No platform shape fits: the older rule decides.
            ("/gems/foo-1.0.0-weird-os.gem", "pkg:gem/foo@1.0.0"),
        ] {
            assert_eq!(
                Gem.recognize_artifact(path).unwrap().as_str(),
                purl,
                "{path}"
            );
        }
    }

    #[test]
    fn recognizes_a_prerelease_version() {
        assert_eq!(
            Gem.recognize_artifact("/gems/rails-7.1.0.beta1.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/rails@7.1.0.beta1"
        );
    }

    #[test]
    fn recognizes_through_a_query_string() {
        assert_eq!(
            Gem.recognize_artifact("/gems/rake-13.0.6.gem?token=a/b")
                .unwrap()
                .as_str(),
            "pkg:gem/rake@13.0.6"
        );
    }

    // The canonical example pURLs from the gem type definition. gem has no
    // namespace and no name normalization, so the name maps verbatim; `platform`
    // is an optional qualifier the recognizer does not synthesize, so the
    // platform example reduces to its base identity.
    // https://github.com/package-url/purl-spec/blob/main/docs/types/definitions/gem-definition.md
    #[test]
    fn matches_gem_spec_examples() {
        // `pkg:gem/ruby-advisory-db-check@0.12.4` — plain gem.
        assert_eq!(
            Gem.recognize_artifact("/gems/ruby-advisory-db-check-0.12.4.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/ruby-advisory-db-check@0.12.4"
        );
        // `pkg:gem/jruby-launcher@1.1.2?platform=java` — the `?platform=java`
        // qualifier is dropped to the base identity (see note above).
        assert_eq!(
            Gem.recognize_artifact("/gems/jruby-launcher-1.1.2-java.gem")
                .unwrap()
                .as_str(),
            "pkg:gem/jruby-launcher@1.1.2"
        );
        // A spec-valid qualifier string is still carried verbatim by `Purl`, with
        // the gem type extractable with the qualifier present.
        let qualified = Purl::from_raw("pkg:gem/jruby-launcher@1.1.2?platform=java");
        assert_eq!(qualified.package_type(), Some("gem"));
    }

    #[test]
    fn ignores_metadata_and_unrecognized_shapes() {
        // Compact-index metadata, not a download.
        assert!(Gem.recognize_artifact("/info/rake").is_none());
        assert!(Gem.recognize_artifact("/versions").is_none());
        assert!(
            Gem.recognize_artifact("/elsewhere/rake-13.0.6.gem")
                .is_none()
        );
        assert!(Gem.recognize_artifact("/gems/rake.gem").is_none());
        assert!(Gem.recognize_artifact("/gems/rake-13.0.6.tar").is_none());
    }
}
