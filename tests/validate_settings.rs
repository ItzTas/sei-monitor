mod support;

use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::net::TcpListener;
use std::path::Path;
use std::time::{Duration, Instant};

use monitor_hub_sdk::config::from_lookup;
use monitor_hub_sdk::settings;
use monitor_hub_sdk_testkit::settings::command_with_document;
use serde_json::{Value, json};

use sei_monitor::config::SETTINGS;
use support::fake_sei::{FakeSei, ORG_ACRONYM, TIME_ZONE, USERNAME};
use support::process::{COOKIE, Exited, ShortTempDir, run_command, run_isolated};

const LIMIT: Duration = Duration::from_secs(5);
const AT_ONCE: Duration = Duration::from_secs(1);
const VALID: &str = "{\"problems\":[]}\n";
const PASSWORD_MARKER: &str = "pw-marker-5e1c";
const DB_PASSWORD_MARKER: &str = "db-pass-marker-77a";
const DB_HOST_MARKER: &str = "db-host-marker-3c9";
const URL_MARKER: &str = "url-marker-2a8";
const MISTYPED_PASSWORD: i64 = 8675309;
const MARKERS: [&str; 5] = [
    PASSWORD_MARKER,
    DB_PASSWORD_MARKER,
    DB_HOST_MARKER,
    URL_MARKER,
    "8675309",
];

type Env = Vec<(&'static str, String)>;

/// The fake SEI, and a listener where Postgres would be that nothing should connect to.
struct Base {
    fake: FakeSei,
    database: TcpListener,
}

impl Base {
    fn start() -> Base {
        let database = TcpListener::bind("127.0.0.1:0").expect("listen where Postgres would");
        database
            .set_nonblocking(true)
            .expect("a non-blocking listener");
        Base {
            fake: FakeSei::start(),
            database,
        }
    }

    fn port(&self) -> u16 {
        self.database
            .local_addr()
            .expect("the listener's address")
            .port()
    }

    fn env(&self) -> Env {
        vec![
            ("SEI_URL", self.fake.url()),
            ("SEI_API_URL", self.fake.api_url()),
            ("SEI_USERNAME", USERNAME.to_owned()),
            ("SEI_PASSWORD", PASSWORD_MARKER.to_owned()),
            ("SEI_ORG", ORG_ACRONYM.to_owned()),
            ("SEI_TIMEZONE", TIME_ZONE.to_owned()),
            (
                "DATABASE_URL",
                format!(
                    "postgres://monitor:{DB_PASSWORD_MARKER}@127.0.0.1:{}/monitor",
                    self.port()
                ),
            ),
        ]
    }
}

fn with(env: &Env, name: &'static str, value: &str) -> Env {
    let mut env = without(env, name);
    env.push((name, value.to_owned()));
    env
}

fn without(env: &Env, name: &str) -> Env {
    env.iter()
        .filter(|(known, _)| *known != name)
        .cloned()
        .collect()
}

fn borrowed(env: &Env) -> Vec<(&str, &str)> {
    env.iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect()
}

fn document_of(env: &Env) -> Value {
    let declaration = settings::parse(SETTINGS.as_bytes()).expect("settings.json");
    let document = from_lookup(&declaration, |name| {
        env.iter()
            .find(|(known, _)| *known == name)
            .map(|(_, value)| OsString::from(value))
    })
    .expect("a document from the variables");
    Value::Object(document)
}

fn answer(problems: &[(&str, &str)]) -> String {
    let problems: Vec<String> = problems
        .iter()
        .map(|(path, message)| {
            format!(
                "{{\"path\":{},\"message\":{}}}",
                json!(path),
                json!(message)
            )
        })
        .collect();
    format!("{{\"problems\":[{}]}}\n", problems.join(","))
}

fn validate(base: &Base, env: &Env) -> Exited {
    let dir = ShortTempDir::new();
    let exited = run_isolated(&["validate-settings"], &borrowed(env), dir.path(), LIMIT);
    untouched(base, &exited, &dir);
    exited
}

fn validate_document(base: &Base, document: &Value, env: &Env) -> Exited {
    let dir = ShortTempDir::new();
    let bytes = serde_json::to_vec(document).expect("encode the document");
    let mut handed = command_with_document(
        env!("CARGO_BIN_EXE_sei-monitor"),
        &["validate-settings"],
        &bytes,
    )
    .expect("write the document");
    handed.command.envs(borrowed(env)).current_dir(dir.path());
    let exited = run_command(&mut handed.command, LIMIT);
    untouched(base, &exited, &dir);
    exited
}

// The markers come first, with messages that never print the output.
fn untouched(base: &Base, exited: &Exited, dir: &ShortTempDir) {
    for (index, marker) in MARKERS.iter().enumerate() {
        assert!(
            !exited.stdout.contains(marker),
            "stdout shows marker {index}"
        );
        assert!(
            !exited.stderr.contains(marker),
            "stderr shows marker {index}"
        );
    }
    assert_eq!(exited.stderr, "");
    assert_eq!(base.fake.requests(), 0, "requests to SEI");
    assert_eq!(base.fake.logins(), 0, "logins to SEI");
    assert_eq!(base.fake.failed_logins(), 0, "failed logins to SEI");
    let connection = base.database.accept().map(drop).map_err(|err| err.kind());
    assert_eq!(
        connection,
        Err(ErrorKind::WouldBlock),
        "a database connection"
    );
    assert!(is_empty(dir.path()), "the working directory is not empty");
}

fn is_empty(dir: &Path) -> bool {
    fs::read_dir(dir)
        .expect("read the directory")
        .next()
        .is_none()
}

#[test]
fn validate_settings_touches_neither_sei_nor_the_database() {
    let base = Base::start();
    let temporary = ShortTempDir::new();

    let exited = validate(&base, &with(&base.env(), "TMPDIR", temporary.text()));

    assert_eq!(exited.status.code(), Some(0));
    assert_eq!(exited.stdout, VALID);
    assert!(is_empty(temporary.path()), "TMPDIR is not empty");
}

#[test]
fn an_unreachable_address_answers_at_once() {
    let base = Base::start();
    let env = with(&base.env(), "SEI_URL", "https://192.0.2.1");
    let env = without(&env, "SEI_API_URL");
    let env = with(
        &env,
        "DATABASE_URL",
        "postgres://monitor:x@192.0.2.1:5432/monitor",
    );

    let started = Instant::now();
    let exited = validate(&base, &env);
    let took = started.elapsed();

    assert_eq!(exited.status.code(), Some(0));
    assert_eq!(exited.stdout, VALID);
    assert!(took < AT_ONCE, "the answer took {took:?}");
}

#[test]
fn an_empty_environment_lists_the_required_settings() {
    let base = Base::start();

    let exited = validate(&base, &Env::new());

    assert_eq!(exited.status.code(), Some(1));
    assert_eq!(
        exited.stdout,
        "{\"problems\":[{\"path\":\"sei_url\",\"message\":\"SEI_URL is required (the SEI address, e.g. https://sei.rr.gov.br)\"},{\"path\":\"sei_username\",\"message\":\"SEI_USERNAME is required\"},{\"path\":\"sei_password\",\"message\":\"SEI_PASSWORD is required\"},{\"path\":\"sei_org\",\"message\":\"SEI_ORG is required (acronym or numeric id; the orgs subcommand lists them)\"},{\"path\":\"database_url\",\"message\":\"DATABASE_URL: set the Postgres address, postgres://user:password@host/database\"}]}\n"
    );
}

#[test]
fn the_hub_cookie_changes_nothing() {
    let base = Base::start();

    for env in [base.env(), Env::new()] {
        let alone = validate(&base, &env);
        let with_cookie = validate(&base, &with(&env, COOKIE.0, COOKIE.1));

        assert_eq!(with_cookie.status.code(), alone.status.code());
        assert_eq!(with_cookie.stdout, alone.stdout);
        assert_eq!(with_cookie.stderr, alone.stderr);
        assert!(!with_cookie.stdout.contains("|grpc"), "a handshake line");
    }
}

#[test]
fn every_problem_names_its_path() {
    let base = Base::start();

    let exited = validate(&base, &invalid_env(&base));

    assert_eq!(exited.status.code(), Some(1));
    assert_eq!(
        exited.stdout,
        "{\"problems\":[{\"path\":\"notification_detail\",\"message\":\"NOTIFICATION_DETAIL: use minimal or full (got \\\"verbose\\\")\"},{\"path\":\"sei_concurrency\",\"message\":\"SEI_CONCURRENCY: use a whole number from 1 to 10 (got \\\"0\\\")\"},{\"path\":\"poll_interval\",\"message\":\"POLL_INTERVAL: the minimum is 5m0s, to keep the load on the agency's SEI low (got 1m)\"}]}\n"
    );
}

fn invalid_env(base: &Base) -> Env {
    let env = with(&base.env(), "NOTIFICATION_DETAIL", "verbose");
    let env = with(&env, "SEI_CONCURRENCY", "0");
    with(&env, "POLL_INTERVAL", "1m")
}

#[test]
fn a_problem_across_fields_names_the_field_to_change() {
    let base = Base::start();
    let env = with(&base.env(), "RETURN_WARNING_DAYS", "30");

    let exited = validate(&base, &with(&env, "RETENTION_DAYS", "31"));

    assert_eq!(exited.status.code(), Some(1));
    assert_eq!(
        exited.stdout,
        answer(&[(
            "retention_days",
            "RETENTION_DAYS: keep events for at least 32 days, RETURN_WARNING_DAYS plus 2, or use 0 to keep them forever (got 31)",
        )])
    );
}

#[test]
fn validate_settings_never_prints_a_secret() {
    let base = Base::start();
    let mysql = format!("mysql://monitor:{DB_PASSWORD_MARKER}@{DB_HOST_MARKER}.invalid/monitor");
    let cases = [
        (
            with(
                &base.env(),
                "DATABASE_URL",
                &format!(
                    "postgres://monitor:{DB_PASSWORD_MARKER}@{DB_HOST_MARKER}.invalid/monitor"
                ),
            ),
            0,
            None,
        ),
        (
            with(&base.env(), "DATABASE_URL", &mysql),
            1,
            Some(answer(&[(
                "database_url",
                "DATABASE_URL: use postgres://user:password@host/database",
            )])),
        ),
        (
            with(
                &base.env(),
                "SEI_URL",
                &format!("https://user:{URL_MARKER}@sei.example.org"),
            ),
            1,
            None,
        ),
    ];

    for (index, (env, code, expected)) in cases.iter().enumerate() {
        let from_env = validate(&base, env);
        let from_document = validate_document(&base, &document_of(env), &Env::new());

        for (source, exited) in [("environment", from_env), ("document", from_document)] {
            assert_eq!(exited.status.code(), Some(*code), "case {index}, {source}");
            if let Some(expected) = expected {
                assert_eq!(&exited.stdout, expected, "case {index}, {source}");
            }
        }
    }
}

#[test]
fn a_secret_of_another_type_never_reaches_the_answer() {
    let base = Base::start();
    let mut document = document_of(&base.env());
    document["sei_password"] = json!(MISTYPED_PASSWORD);

    let exited = validate_document(&base, &document, &Env::new());

    assert_eq!(exited.status.code(), Some(1));
    assert_eq!(exited.stdout, answer(&[("sei_password", "must be string")]));
}

#[test]
fn a_document_on_descriptor_3_gives_the_same_answers() {
    let base = Base::start();

    for env in [base.env(), invalid_env(&base)] {
        let from_env = validate(&base, &env);
        let from_document = validate_document(&base, &document_of(&env), &Env::new());

        assert_eq!(from_document.status.code(), from_env.status.code());
        assert_eq!(from_document.stdout, from_env.stdout);
    }
}

#[test]
fn the_document_wins_over_the_environment() {
    let base = Base::start();

    let exited = validate_document(
        &base,
        &document_of(&base.env()),
        &vec![("SEI_CONCURRENCY", "0".to_owned())],
    );

    assert_eq!(exited.status.code(), Some(0));
    assert_eq!(exited.stdout, VALID);
}

#[test]
fn database_addresses_the_start_refuses_are_refused() {
    let base = Base::start();
    let cases = [
        (
            format!("postgres://monitor@127.0.0.1:{}/monitor", base.port()),
            "DATABASE_URL has no password: add the role's password to the URL",
        ),
        (
            format!(
                "postgres://monitor:{DB_PASSWORD_MARKER}@127.0.0.1:{}/monitor?channel_binding=require",
                base.port()
            ),
            "DATABASE_URL's channel_binding needs TLS, and the monitor connects without TLS",
        ),
    ];

    for (url, message) in cases {
        let env = with(&base.env(), "DATABASE_URL", &url);
        let from_env = validate(&base, &env);
        let from_document = validate_document(&base, &document_of(&env), &Env::new());

        for (source, exited) in [("environment", from_env), ("document", from_document)] {
            assert_eq!(exited.status.code(), Some(1), "{message}, {source}");
            assert_eq!(
                exited.stdout,
                answer(&[("database_url", message)]),
                "{message}, {source}"
            );
        }
    }
}
