//! Journeys against the shipped `larry model` command (larry#83), as an
//! operator lives them: set `LARRY_MODEL_*`, pipe a prompt, read the reply.
//!
//! Source: the OpenAI chat-completions contract the 9router gateway speaks and
//! POSIX process conventions (exit status, stdout for the answer, stderr for
//! the diagnostic). Requirement proved: the shipped binary sends the prompt and
//! the operator's key to the configured gateway, prints the reply, retries a
//! 5xx, and refuses a missing key, an empty or oversize prompt, a bad setting
//! and an unreachable gateway with a typed message and a failing exit, sending
//! nothing it should not. Each child runs with a cleared environment, so the
//! developer's own key can never reach a test.

#[path = "support/json_at.rs"]
mod json_at;
use json_at::At;

#[path = "support/http_wire.rs"]
mod http_wire;
#[path = "support/mock_model.rs"]
mod mock_model;

#[path = "support/coverage.rs"]
mod coverage;
#[path = "support/larry_guard.rs"]
mod larry_guard;
use larry_guard::Larry;

use std::error::Error;
use std::io::{self, Write};
use std::net::{Ipv6Addr, TcpListener, TcpStream};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use lgwks_std::json::{self, Value};
use mock_model::{Config, Fault};

/// What every test here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Round trips the latency case samples.
const SAMPLES: u64 = 32;

/// Run `larry model` with only `env` set and `prompt` on stdin.
fn larry_model(env: &[(&str, String)], prompt: &[u8]) -> Result<Output, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
    command
        .arg("model")
        .env_clear()
        .envs(env.iter().map(|entry| (entry.0, entry.1.as_str())))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    coverage::forward(&mut command);
    let mut child = Larry::spawn(&mut command)?;
    let mut stdin = child.stdin.take().ok_or("child stdin was not piped")?;
    stdin.write_all(prompt)?;
    drop(stdin);
    Ok(child.wait_with_output()?)
}

/// The settings an operator exports for the gateway at `addr`.
fn operator(addr: std::net::SocketAddr) -> Vec<(&'static str, String)> {
    vec![
        ("LARRY_MODEL_URL", format!("http://{addr}/v1")),
        ("LARRY_MODEL", String::from("mock-model")),
        ("LARRY_MODEL_KEY", String::from("cli-key")),
        ("LARRY_MODEL_BACKOFF_MS", String::from("0")),
    ]
}

/// The child's stderr as text.
fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The sample at percentile `per_cent` of `sorted`, nearest rank.
fn percentile(sorted: &[Duration], per_cent: usize) -> Duration {
    let rank = sorted.len().saturating_mul(per_cent).div_ceil(100);
    match sorted.get(rank.saturating_sub(1)) {
        Some(&sample) => sample,
        None => Duration::ZERO,
    }
}

#[test]
fn a_prompt_on_stdin_prints_the_gateway_reply() -> TestResult {
    let mut latencies = Vec::new();
    for seed in 0..SAMPLES {
        mock_model::run(Config::seeded(seed), |handle| {
            let started = Instant::now();
            let output = larry_model(&operator(handle.addr()), b"summarise the plan\n")?;
            latencies.push(started.elapsed());
            assert!(
                output.status.success(),
                "seed {seed}: exit {:?}, stderr {}",
                output.status,
                stderr_of(&output)
            );
            let reply = String::from_utf8(output.stdout)?;
            assert!(
                !reply.trim().is_empty(),
                "seed {seed}: the reply is printed"
            );
            let sent: Value = json::from_slice(handle.requests().first().ok_or("no request")?)?;
            assert_eq!(
                *sent.at("/messages/0/content")?,
                "summarise the plan",
                "seed {seed}: the prompt reached the gateway as one user turn"
            );
            assert_eq!(
                handle.authorizations(),
                [Some(String::from("Bearer cli-key"))],
                "seed {seed}: the operator's key, and only it, reached the gateway"
            );
            Ok::<_, Box<dyn Error>>(())
        })?;
    }
    latencies.sort_unstable();
    let line = format!(
        "larry model round trip over {SAMPLES} runs: p50 {:?} p95 {:?} p99 {:?}\n",
        percentile(&latencies, 50),
        percentile(&latencies, 95),
        percentile(&latencies, 99)
    );
    let mut report = io::stderr().lock();
    report.write_all(line.as_bytes())?;
    Ok(())
}

#[test]
fn a_server_error_then_success_retries_through_the_binary() -> TestResult {
    let config = Config {
        script: vec![Some(Fault::ServerError { status: 502 }), None],
        ..Config::seeded(11)
    };
    mock_model::run(config, |handle| {
        let output = larry_model(&operator(handle.addr()), b"retry me")?;
        assert!(output.status.success(), "stderr {}", stderr_of(&output));
        assert_eq!(handle.served(), 2, "one 502, then the retry");
        Ok(())
    })
}

#[test]
fn a_rate_limit_is_reported_at_once_never_waited_out() -> TestResult {
    let config = Config {
        script: vec![
            Some(Fault::RateLimit {
                retry_after_secs: 30,
            }),
            None,
        ],
        ..Config::seeded(14)
    };
    mock_model::run(config, |handle| {
        let started = Instant::now();
        let output = larry_model(&operator(handle.addr()), b"busy?")?;
        assert!(
            !output.status.success(),
            "a 429 the check will not wait out fails"
        );
        assert!(
            stderr_of(&output).contains("retry after 30s"),
            "the diagnostic carries the gateway's hint: {}",
            stderr_of(&output)
        );
        assert_eq!(handle.served(), 1, "the request is not resent early");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the check returned without waiting out the hint"
        );
        Ok(())
    })
}

/// A gateway that answers every request 429 with `hint` as its `Retry-After`, until a
/// connection that sends nothing: what `larry model` printed and the requests it sent.
fn limited_by(hint: &str) -> Result<(Output, u32), Box<dyn Error>> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let addr = listener.local_addr()?;
    std::thread::scope(|scope| {
        let server = scope.spawn(|| -> io::Result<u32> {
            let mut served = 0_u32;
            loop {
                let (mut stream, _) = listener.accept()?;
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                if http_wire::read_request(&mut stream, 65_536).is_err() {
                    return Ok(served);
                }
                served = served.saturating_add(1);
                let header = [("Retry-After", hint.to_owned())];
                stream.write_all(&http_wire::render(429, &header, b"", 0, true))?;
            }
        });
        let output = larry_model(&operator(addr), b"busy?");
        // A connection closed with nothing sent ends the gateway.
        drop(TcpStream::connect(addr)?);
        match server.join() {
            Ok(served) => Ok((output?, served?)),
            Err(_) => Err("the gateway thread panicked".into()),
        }
    })
}

/// RFC 9110 5.6.7 and 10.2.3: `Retry-After` is delta-seconds or an HTTP-date in any of its
/// three forms (larry#509). A hint still ahead is shown, clamped to one day, and the request
/// is not resent early; a date already past asks for no wait, so the attempts go on; a header
/// that is neither leaves the backoff, here zero, to decide.
#[test]
fn a_date_form_retry_after_is_honoured() -> TestResult {
    let cases = [
        ("Fri, 31 Dec 9999 23:59:59 GMT", Some("86400s"), 1),
        ("Wednesday, 01-Jan-70 00:00:00 GMT", Some("86400s"), 1),
        ("Fri Dec 31 23:59:59 9999", Some("86400s"), 1),
        ("99999999999999999999999", Some("86400s"), 1),
        ("120", Some("120s"), 1),
        ("Sun, 06 Nov 1994 08:49:37 GMT", Some("0s"), 3),
        ("Sun Nov  6 08:49:37 1994", Some("0s"), 3),
        ("Fri, 31 Feb 9999 23:59:59 GMT", None, 3),
        ("+5", None, 3),
        ("soon", None, 3),
    ];
    for (hint, shown_as, sends) in cases {
        let (output, served) = limited_by(hint)?;
        let shown = stderr_of(&output);
        assert!(!output.status.success(), "{hint}: a 429 fails");
        match shown_as {
            Some(wait) => assert!(
                shown.contains(&format!("retry after {wait}")),
                "{hint}: the person sees the wait: {shown}"
            ),
            None => assert!(
                !shown.contains("retry after"),
                "{hint}: no wait is invented: {shown}"
            ),
        }
        assert_eq!(served, sends, "{hint}: requests sent");
    }
    Ok(())
}

#[test]
fn a_missing_key_exits_nonzero_and_sends_nothing() -> TestResult {
    mock_model::run(Config::seeded(12), |handle| {
        let mut env = operator(handle.addr());
        env.retain(|entry| entry.0 != "LARRY_MODEL_KEY");
        let output = larry_model(&env, b"hello")?;
        assert!(!output.status.success(), "a missing key fails");
        assert!(
            stderr_of(&output).contains("LARRY_MODEL_KEY"),
            "the diagnostic names the variable"
        );
        assert!(output.stdout.is_empty(), "nothing is printed as a reply");
        assert_eq!(handle.served(), 0, "nothing reached the gateway");
        Ok(())
    })
}

#[test]
fn an_empty_or_oversize_prompt_is_refused_before_sending() -> TestResult {
    mock_model::run(Config::seeded(13), |handle| {
        let empty = larry_model(&operator(handle.addr()), b" \n\n")?;
        assert!(!empty.status.success(), "an empty prompt fails");
        assert!(
            stderr_of(&empty).contains("empty"),
            "the diagnostic says why"
        );
        let huge = vec![b'y'; 1_048_577];
        let oversize = larry_model(&operator(handle.addr()), &huge)?;
        assert!(!oversize.status.success(), "an oversize prompt fails");
        assert!(
            stderr_of(&oversize).contains("size bound"),
            "the diagnostic names the bound"
        );
        assert_eq!(handle.served(), 0, "neither reached the gateway");
        Ok(())
    })
}

/// A prompt leaves the machine, so a `LARRY_POLICY` without `net.egress` refuses
/// it before the key is read or a byte is sent (OWASP ASVS 4.0.3 §4.1.3,
/// larry#589).
#[test]
fn a_policy_without_net_egress_sends_nothing() -> TestResult {
    mock_model::run(Config::seeded(23), |handle| {
        let mut env = operator(handle.addr());
        env.push(("LARRY_POLICY", String::from("model.invoke")));
        let output = larry_model(&env, b"hello")?;
        assert!(!output.status.success(), "refused");
        assert!(
            stderr_of(&output).contains("gate: policy_refuses: net.egress"),
            "the refusal names the scope: {}",
            stderr_of(&output)
        );
        assert!(output.stdout.is_empty(), "nothing is printed as a reply");
        assert_eq!(handle.served(), 0, "nothing reached the gateway");
        Ok(())
    })
}

/// `0.0.0.0` reaches a listener on this machine and is not loopback (RFC 1122
/// section 3.2.1.3), so a plaintext gateway there is refused before any byte
/// leaves: the listener holds no connection from `larry model`.
#[test]
fn a_plaintext_gateway_off_loopback_is_refused_and_no_connection_is_made() -> TestResult {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let mut env = operator(std::net::SocketAddr::from(([0, 0, 0, 0], port)));
    env.push(("LARRY_MODEL_ATTEMPTS", String::from("1")));
    let output = larry_model(&env, b"hello")?;
    assert!(!output.status.success(), "plaintext off loopback fails");
    assert!(
        stderr_of(&output).contains("requires https"),
        "typed transport refusal: {}",
        stderr_of(&output)
    );
    assert_eq!(
        listener.accept().map_err(|cause| cause.kind()).err(),
        Some(io::ErrorKind::WouldBlock),
        "larry opened no connection"
    );
    // The same address does reach the listener, so the empty queue means
    // something.
    let _probe = TcpStream::connect(("0.0.0.0", port))?;
    listener.set_nonblocking(false)?;
    listener.accept()?;
    Ok(())
}

/// A proxy variable beside a plaintext route is refused before anything is sent
/// (larry#602), though lgwks_std 6 would dial loopback direct (larry#930), and the call
/// goes straight to the gateway once `NO_PROXY` names the host.
#[test]
fn a_proxy_variable_never_carries_a_loopback_call() -> TestResult {
    let proxy = TcpListener::bind(("127.0.0.1", 0))?;
    proxy.set_nonblocking(true)?;
    let through = format!("http://{}", proxy.local_addr()?);
    let untouched = |output: &Output| {
        assert_eq!(
            proxy.accept().map_err(|cause| cause.kind()).err(),
            Some(io::ErrorKind::WouldBlock),
            "nothing went to the proxy: {}",
            stderr_of(output)
        );
    };
    mock_model::run(Config::seeded(19), |handle| {
        for name in [
            "ALL_PROXY",
            "all_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
        ] {
            let mut env = operator(handle.addr());
            env.push(("LARRY_MODEL_ATTEMPTS", String::from("1")));
            env.push(("LARRY_MODEL_TIMEOUT_MS", String::from("5000")));
            env.push((name, through.clone()));
            let refused = larry_model(&env, b"direct")?;
            untouched(&refused);
            assert!(!refused.status.success(), "{name}: refused");
            assert!(
                stderr_of(&refused).contains(&format!("{name} would send it to a proxy")),
                "{name}: typed refusal: {}",
                stderr_of(&refused)
            );
            assert_eq!(handle.served(), 0, "{name}: nothing was sent");
        }
        let mut env = operator(handle.addr());
        env.push(("HTTP_PROXY", through.clone()));
        env.push(("NO_PROXY", String::from("example.test,127.0.0.1")));
        let direct = larry_model(&env, b"direct")?;
        untouched(&direct);
        assert!(direct.status.success(), "stderr {}", stderr_of(&direct));
        assert_eq!(handle.served(), 1, "the gateway was reached itself");
        Ok(())
    })
}

/// ureq 3.5.1 matches `NO_PROXY` against the host as the URL writes it, an IPv6
/// literal with its brackets (RFC 3986 section 3.2.2, larry#615). Each list
/// either reaches the `[::1]` gateway itself or is refused with nothing sent,
/// and no plaintext call ever reaches the proxy. The https route, which Larry
/// leaves to `lgwks_std::http`, goes to the loopback gateway direct under either spelling.
#[test]
fn a_proxy_never_carries_a_bracketed_loopback_call() -> TestResult {
    let proxy = TcpListener::bind(("127.0.0.1", 0))?;
    proxy.set_nonblocking(true)?;
    let through = format!("http://{}", proxy.local_addr()?);
    let reached = || match proxy.accept() {
        Ok(_) => Ok(true),
        Err(cause) if cause.kind() == io::ErrorKind::WouldBlock => Ok(false),
        Err(cause) => Err(cause),
    };
    let bracketed = || Config {
        host: Ipv6Addr::LOCALHOST.into(),
        ..Config::seeded(20)
    };
    // Each list, and whether the plaintext call runs past it.
    let lists = [
        ("[::1]", true),
        ("example.test,[::1]", true),
        ("*", true),
        ("::1", false),
        ("::1/128", false),
        ("[::1]:{port}", false),
        ("[0:0:0:0:0:0:0:1]", false),
        ("example.test, [::1]", false),
        ("localhost,127.0.0.1", false),
        ("", false),
    ];
    for bypass in ["NO_PROXY", "no_proxy"] {
        for (list, runs) in lists {
            mock_model::run(bracketed(), |handle| {
                let list = list.replace("{port}", &handle.addr().port().to_string());
                let mut env = operator(handle.addr());
                env.push(("LARRY_MODEL_ATTEMPTS", String::from("1")));
                env.push(("HTTP_PROXY", through.clone()));
                env.push((bypass, list.clone()));
                let output = larry_model(&env, b"direct")?;
                let said = stderr_of(&output);
                assert!(
                    !reached()?,
                    "{bypass}={list}: the proxy was reached: {said}"
                );
                assert_eq!(output.status.success(), runs, "{bypass}={list}: {said}");
                assert_eq!(handle.served(), u64::from(runs), "{bypass}={list}");
                assert_eq!(
                    said.contains("name [::1] in NO_PROXY"),
                    !runs,
                    "{bypass}={list}: the refusal names the form that works: {said}"
                );
                Ok::<_, Box<dyn Error>>(())
            })?;
        }
    }
    // lgwks_std 6 never proxies a loopback target, whichever spelling the list uses (larry#930).
    for (list, proxied) in [("::1", false), ("[::1]", false)] {
        mock_model::run(bracketed(), |handle| {
            let mut env = operator(handle.addr());
            env.retain(|entry| entry.0 != "LARRY_MODEL_URL");
            env.push(("LARRY_MODEL_URL", format!("https://{}/v1", handle.addr())));
            env.push(("LARRY_MODEL_ATTEMPTS", String::from("1")));
            env.push(("LARRY_MODEL_TIMEOUT_MS", String::from("1000")));
            env.push(("HTTPS_PROXY", through.clone()));
            env.push(("NO_PROXY", String::from(list)));
            let output = larry_model(&env, b"direct")?;
            assert_eq!(
                reached()?,
                proxied,
                "ureq with NO_PROXY={list}: {}",
                stderr_of(&output)
            );
            Ok::<_, Box<dyn Error>>(())
        })?;
    }
    Ok(())
}

#[test]
fn a_bad_setting_or_a_dead_gateway_is_a_typed_diagnostic() -> TestResult {
    let closed = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?;
    let dead = larry_model(&operator(closed), b"hello")?;
    assert!(!dead.status.success(), "an unreachable gateway fails");
    assert!(
        stderr_of(&dead).contains("could not be reached"),
        "the diagnostic says the gateway is unreachable: {}",
        stderr_of(&dead)
    );
    let mut env = operator(closed);
    env.push(("LARRY_MODEL_ATTEMPTS", String::from("many")));
    let bad = larry_model(&env, b"hello")?;
    assert!(!bad.status.success(), "a bad setting fails");
    assert!(
        stderr_of(&bad).contains("LARRY_MODEL_ATTEMPTS is not a whole number"),
        "the diagnostic names the variable: {}",
        stderr_of(&bad)
    );
    Ok(())
}

#[test]
fn a_gateway_slower_than_the_timeout_is_a_timeout_through_the_binary() -> TestResult {
    let config = Config {
        script: vec![Some(Fault::Delay)],
        ..Config::seeded(15)
    };
    mock_model::run(config, |handle| {
        let mut env = operator(handle.addr());
        env.push(("LARRY_MODEL_TIMEOUT_MS", String::from("200")));
        let output = larry_model(&env, b"slow")?;
        handle.release_delayed();
        assert!(!output.status.success(), "a timed-out exchange fails");
        assert!(
            stderr_of(&output).contains("timed out"),
            "the diagnostic says the gateway timed out: {}",
            stderr_of(&output)
        );
        assert_eq!(handle.served(), 1, "a timeout is never resent");
        Ok(())
    })
}

#[test]
fn a_padded_openrouter_reply_prints_its_content() -> TestResult {
    let padded = Config {
        script: vec![Some(Fault::PaddedDone)],
        ..Config::seeded(16)
    };
    let framed = mock_model::run(padded, |handle| {
        larry_model(&operator(handle.addr()), b"framed")
    })?;
    let bare = mock_model::run(Config::seeded(16), |handle| {
        larry_model(&operator(handle.addr()), b"framed")
    })?;
    assert!(framed.status.success(), "stderr {}", stderr_of(&framed));
    assert_eq!(
        framed.stdout, bare.stdout,
        "the padded framing prints the same reply as the bare document (larry#128)"
    );
    Ok(())
}

#[test]
fn a_refusal_shows_the_gateway_reason_without_terminal_control() -> TestResult {
    let config = Config {
        script: vec![Some(Fault::HostileRefusal { status: 401 })],
        ..Config::seeded(17)
    };
    mock_model::run(config, |handle| {
        let output = larry_model(&operator(handle.addr()), b"expired?")?;
        assert!(!output.status.success(), "a 401 fails");
        let shown = stderr_of(&output);
        assert!(
            shown.contains("refused with status 401:  [31mexpired key"),
            "the operator sees the gateway's reason: {shown:.120}"
        );
        assert!(
            !shown.trim_end().chars().any(char::is_control),
            "no escape or bell reaches the terminal"
        );
        assert_eq!(handle.served(), 1, "a 401 is never retried");
        Ok(())
    })
}

/// larry#396, larry#513: a reply cut at the token limit, stopped by a filter or sent with no
/// reason fails `larry model` naming why, sends nothing to stdout and is sent once; a finished
/// reply with no content is the model's answer and prints nothing.
#[test]
fn a_cut_reply_fails_naming_its_reason_and_an_empty_one_prints_nothing() -> TestResult {
    let cuts = [
        (Fault::Finish { reason: "length" }, "length"),
        (
            Fault::Finish {
                reason: "content_filter",
            },
            "content_filter",
        ),
        (Fault::Finish { reason: "" }, "absent"),
    ];
    let config = Config {
        script: cuts
            .iter()
            .map(|&(fault, _)| Some(fault))
            .chain([Some(Fault::EmptyContent)])
            .collect(),
        ..Config::seeded(18)
    };
    mock_model::run(config, |handle| {
        for (sent, (_, reason)) in (1_u64..).zip(cuts) {
            let cut = larry_model(&operator(handle.addr()), b"long")?;
            assert!(!cut.status.success(), "{reason}: a cut reply fails");
            assert!(cut.stdout.is_empty(), "{reason}: no cut text is printed");
            let shown = stderr_of(&cut);
            assert!(
                shown.contains(&format!(
                    "did not finish its reply (finish_reason {reason})"
                )),
                "the operator sees why: {shown:.160}"
            );
            assert_eq!(handle.served(), sent, "{reason}: never retried");
        }
        let empty = larry_model(&operator(handle.addr()), b"nothing")?;
        assert!(empty.status.success(), "stderr {}", stderr_of(&empty));
        assert!(
            String::from_utf8_lossy(&empty.stdout).trim().is_empty(),
            "an empty answer prints nothing"
        );
        Ok(())
    })
}

#[test]
fn the_same_seed_through_the_binary_replays_one_trace() -> TestResult {
    let trace = |seed: u64| {
        mock_model::run(Config::seeded(seed), |handle| {
            let output = larry_model(&operator(handle.addr()), b"replay")?;
            assert!(output.status.success(), "stderr {}", stderr_of(&output));
            Ok::<_, Box<dyn Error>>((handle.trace_hash(), output.stdout))
        })
    };
    for seed in 0..8 {
        let one = trace(seed)?;
        let two = trace(seed)?;
        assert_eq!(
            one, two,
            "seed {seed}: one seed, one trace and one printed reply"
        );
    }
    Ok(())
}
