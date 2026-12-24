//! How much of a subscription is used: the 5 hours and the week.
//!
//! Claude Code says so after its answers (`rate_limit_event`), and when it is
//! asked (`get_usage`), which takes no AI and counts for nothing. Codex does the
//! same (see [`super::codex`]). `agy` says it only when it is asked (`agy usage`).

use std::process::Stdio;
use std::time::Duration;

use mesa_proto::{HarnessId, PlanLimit};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::time::timeout;

use super::ansi::strip_ansi;
use super::codex::codex_plan;
use super::run::{claude_args, exec_script, read_stderr};
use super::stream::{is_auth_error, truncate_chars};
use crate::ci::rfc3339_to_ms;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};

const ANSWERS_WITHIN: Duration = Duration::from_secs(30);
/// So much of what a CLI complains about is shown.
const COMPLAINT_LIMIT: usize = 200;

/// Why a CLI told no limits, for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanProblem {
    pub text: String,
    /// It wants a new sign-in.
    pub signed_out: bool,
}

impl From<String> for PlanProblem {
    fn from(text: String) -> Self {
        Self {
            text,
            signed_out: false,
        }
    }
}

impl From<&str> for PlanProblem {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// `agy` says "Please sign in to view account usage."
fn asks_to_sign_in(text: &str) -> bool {
    is_auth_error(text) || text.to_lowercase().contains("sign in")
}

/// The limits in a `rate_limit_event`. Shares are 0 to 1, times are in seconds.
pub(super) fn from_event(value: &Value) -> Vec<PlanLimit> {
    let Some(info) = value.get("rate_limit_info") else {
        return Vec::new();
    };
    if let Some(windows) = info.get("unifiedWindows").and_then(Value::as_object) {
        let read = windows.iter().filter_map(|(key, one)| of_event(key, one));
        return in_order(read.collect());
    }
    // Older ones only name the limit that is nearly used up.
    let key = info.get("rateLimitType").and_then(Value::as_str);
    in_order(
        key.and_then(|key| of_event(key, info))
            .into_iter()
            .collect(),
    )
}

fn of_event(key: &str, one: &Value) -> Option<PlanLimit> {
    let resets_at = one.get("resetsAt").and_then(Value::as_f64).unwrap_or(0.0);
    limit(
        key,
        one.get("utilization")?.as_f64()? * 100.0,
        (resets_at * 1000.0) as u64,
    )
}

/// The limits in the answer to `get_usage`. Shares are 0 to 100, times are text.
fn from_answer(answer: &Value) -> Vec<PlanLimit> {
    let Some(limits) = answer.get("rate_limits").and_then(Value::as_object) else {
        return Vec::new();
    };
    let read = limits.iter().filter_map(|(key, one)| {
        let resets_at = one.get("resets_at").and_then(Value::as_str).unwrap_or("");
        limit(
            key,
            one.get("utilization")?.as_f64()?,
            rfc3339_to_ms(resets_at),
        )
    });
    in_order(read.collect())
}

fn limit(key: &str, percent: f64, resets_at_ms: u64) -> Option<PlanLimit> {
    // The other ones are money, and names inside Anthropic.
    let known = key == "five_hour" || key.starts_with("seven_day");
    known.then(|| PlanLimit {
        key: key.to_owned(),
        percent: percent.round().clamp(0.0, 100.0) as u8,
        resets_at_ms,
        group: String::new(),
    })
}

/// The limits in the answer of `agy usage --json`. It counts Google's own models apart from
/// the others, and says what is left, not what is used.
fn from_agy(answer: &Value) -> Vec<PlanLimit> {
    let groups = answer["command"]["data"]["groups"].as_array();
    let mut limits = Vec::new();
    for group in groups.into_iter().flatten() {
        let name = group["name"].as_str().unwrap_or_default();
        for bucket in group["buckets"].as_array().into_iter().flatten() {
            let key = match bucket["window"].as_str() {
                Some("5h") => "five_hour",
                Some("weekly") => "seven_day",
                _ => continue,
            };
            let Some(left) = bucket["remaining_fraction"].as_f64() else {
                continue;
            };
            // 1970 stands for "not yet begun".
            let resets_at = bucket["reset_time"].as_str().unwrap_or("");
            let limit = limit(key, (1.0 - left) * 100.0, rfc3339_to_ms(resets_at));
            limits.extend(limit.map(|limit| PlanLimit {
                group: name.to_owned(),
                ..limit
            }));
        }
    }
    // The 5 hours before the week, and the groups in Google's order.
    let place = |limits: &[PlanLimit], group: &str| limits.iter().position(|l| l.group == group);
    let before = limits.clone();
    limits.sort_by_key(|limit| (place(&before, &limit.group), limit.key.clone()));
    limits
}

fn in_order(mut limits: Vec<PlanLimit>) -> Vec<PlanLimit> {
    limits.sort_by(|a, b| a.key.cmp(&b.key));
    limits
}

/// Ask a CLI. An empty answer: signed in with a key, and so without a plan.
pub async fn read_plan(
    id: HarnessId,
    launcher: &ShellLauncher,
) -> Result<Vec<PlanLimit>, PlanProblem> {
    match id {
        HarnessId::Codex => Ok(codex_plan(launcher).await?),
        HarnessId::Agy => agy_plan(launcher).await,
        HarnessId::Claude | HarnessId::Deepseek => claude_plan(launcher).await,
    }
}

async fn agy_plan(launcher: &ShellLauncher) -> Result<Vec<PlanLimit>, PlanProblem> {
    let args = ["agy", "usage", "--json"].map(str::to_owned).to_vec();
    let said = ask(launcher, HarnessId::Agy, args, &[], |said| {
        said["status"].is_string()
    });
    let limits = said.await.and_then(|said| {
        let limits = from_agy(&said);
        let problem = said["error"].as_str().filter(|text| !text.is_empty());
        match limits.is_empty() {
            true => Err(problem.unwrap_or("Antigravity named no limits").to_owned()),
            false => Ok(limits),
        }
    });
    limits.map_err(|text| PlanProblem {
        signed_out: asks_to_sign_in(&text),
        text,
    })
}

async fn claude_plan(launcher: &ShellLauncher) -> Result<Vec<PlanLimit>, PlanProblem> {
    let question = json!({
        "type": "control_request",
        "request_id": "plan",
        "request": {"subtype": "get_usage", "skip_behaviors": true},
    });
    let args = claude_args("", "", true, None);
    let lines = [question];
    let answer = ask(launcher, HarnessId::Claude, args, &lines, |line| {
        line["response"]["request_id"] == "plan"
    });
    let answer = &answer.await?["response"];
    if answer["subtype"] != "success" {
        return Err("This version of Claude cannot say it. Update it.".into());
    }
    let answer = &answer["response"];
    let limits = from_answer(answer);
    if !limits.is_empty() {
        return Ok(limits);
    }
    if answer["rate_limits_available"] == true {
        // Anthropic did not answer it. Each answer of the AI brings the limits, too.
        return Err("Claude has no numbers right now. They come with its next answer.".into());
    }
    // It says the same without a sign-in, with a key, and with one that may not ask for the
    // usage. Its own status tells them apart.
    let args = ["claude", "auth", "status"].map(str::to_owned).to_vec();
    let status = ask(launcher, HarnessId::Claude, args, &[], |said| {
        said["loggedIn"].is_boolean()
    });
    let status = status.await?;
    if status["loggedIn"] == false {
        return Err(PlanProblem {
            text: "Claude is signed out. Sign in again under Providers & Models.".to_owned(),
            signed_out: true,
        });
    }
    match status["authMethod"].as_str() {
        Some("claude.ai" | "oauth_token") => Err(
            "This sign-in may not ask for the usage. Claude's next answer brings it. Or sign \
             out and in again under Providers & Models."
                .into(),
        ),
        _ => Ok(Vec::new()),
    }
}

/// What a CLI says about its own failure: its last line that begins with `Error:`.
fn complaint(stderr: &str) -> Option<String> {
    let clean = strip_ansi(stderr);
    let lines = clean.lines().rev();
    let mut errors = lines.filter_map(|line| line.trim().strip_prefix("Error:"));
    let words = errors.next()?.trim().trim_end_matches('.');
    (!words.is_empty()).then(|| truncate_chars(words, COMPLAINT_LIMIT) + ".")
}

/// Start a CLI only to ask it something. It takes no AI, and it ends after the answer.
pub(super) async fn ask(
    launcher: &ShellLauncher,
    id: HarnessId,
    args: Vec<String>,
    lines: &[Value],
    is_answer: impl Fn(&Value) -> bool,
) -> Result<Value, String> {
    let options = LaunchOptions {
        no_seccomp: false,
        cols: 80,
        rows: 24,
        workspace: None,
        guest_cwd: matches!(launcher, ShellLauncher::Proot { .. }).then(|| "/root".to_owned()),
        exec: Some(GuestExec {
            script: exec_script(id).to_owned(),
            args,
        }),
        extra_env: Vec::new(),
    };
    let plan = build_exec_plan(launcher, &options).map_err(|err| err.to_string())?;
    let mut child = plan
        .into_tokio_command(&[])
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| err.to_string())?;
    let stderr = tokio::spawn(read_stderr(child.stderr.take().expect("piped stderr")));
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut out = BufReader::new(child.stdout.take().expect("piped stdout")).lines();
    let asked: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let answer = async {
        stdin.write_all(asked.as_bytes()).await.ok()?;
        stdin.flush().await.ok()?;
        // An answer is one line. A CLI that is started only for this can spread it over more.
        let mut said = String::new();
        while let Ok(Some(line)) = out.next_line().await {
            said.push_str(&line);
            for text in [&line, &said] {
                let answer = serde_json::from_str::<Value>(text).unwrap_or_default();
                if is_answer(&answer) {
                    return Some(answer);
                }
            }
        }
        None
    };
    let answer = timeout(ANSWERS_WITHIN, answer).await;
    drop(stdin);
    let _ = timeout(Duration::from_secs(3), child.wait()).await;
    let name = id.name();
    match answer {
        Ok(Some(answer)) => Ok(answer),
        Ok(None) => {
            let stderr = timeout(Duration::from_secs(1), stderr).await;
            let stderr = stderr.ok().and_then(Result::ok).unwrap_or_default();
            let said = complaint(&stderr).unwrap_or_else(|| format!("{name} did not say."));
            Err(match asks_to_sign_in(&said) {
                true => said,
                false => format!("{said} An update of {name} may help."),
            })
        }
        Err(_) => Err(format!("{name} gave no answer")),
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::{HarnessId, PlanLimit};
    use serde_json::json;

    use super::{from_agy, from_answer, from_event, PlanProblem};

    fn limit(key: &str, percent: u8, resets_at_ms: u64) -> PlanLimit {
        PlanLimit {
            key: key.to_owned(),
            percent,
            resets_at_ms,
            group: String::new(),
        }
    }

    /// Both as Claude Code 2.1.357 sent them.
    #[test]
    fn both_reports_of_claude_say_the_same() {
        let event = json!({"type": "rate_limit_event", "rate_limit_info": {
            "status": "allowed", "resetsAt": 1798033124, "rateLimitType": "five_hour",
            "overageStatus": "rejected", "isUsingOverage": false,
            "unifiedWindows": {
                "seven_day": {"utilization": 0.13, "resetsAt": 1798425924, "status": "allowed"},
                "five_hour": {"utilization": 0.42, "resetsAt": 1798033124, "status": "allowed"},
            },
        }});
        let expected = [
            limit("five_hour", 42, 1_798_033_124_000),
            limit("seven_day", 13, 1_798_425_924_000),
        ];
        assert_eq!(from_event(&event), expected);
        let answer = json!({"subscription_type": "max", "rate_limits_available": true,
            "rate_limits": {
                "five_hour": {"utilization": 42, "resets_at": "2026-12-23T13:38:44.000Z"},
                "seven_day": {"utilization": 13, "resets_at": "2026-12-28T02:45:24.000Z"},
                "seven_day_opus": null,
                "extra_usage": {"utilization": 3},
            },
        });
        assert_eq!(from_answer(&answer), expected);
    }

    /// As `agy usage --json` answers since 1.5.22.
    #[test]
    fn antigravity_says_what_is_left_for_each_group() {
        let bucket = |window: &str, left: f64, resets: &str| json!({"id": "x", "window": window, "remaining_fraction": left, "reset_time": resets});
        let answer = json!({"status": "SUCCESS", "command": {"name": "usage", "data": {"groups": [
            {"name": "Gemini Models", "buckets": [
                bucket("weekly", 0.03, "2026-12-26T22:48:00Z"),
                bucket("5h", 0.958, "2026-12-24T09:17:00Z"),
                {"id": "gemini-daily", "window": "daily", "remaining_fraction": 0.1},
            ]},
            {"name": "Claude and GPT models", "buckets": [
                bucket("weekly", 1.0, "1970-01-01T00:00:00Z"),
                {"id": "3p-5h", "window": "5h"},
            ]},
        ]}}});
        let of = |group: &str, limit: PlanLimit| PlanLimit {
            group: group.to_owned(),
            ..limit
        };
        let google = "Gemini Models";
        let expected = [
            of(google, limit("five_hour", 4, 1_798_103_820_000)),
            of(google, limit("seven_day", 97, 1_798_325_280_000)),
            of("Claude and GPT models", limit("seven_day", 0, 0)),
        ];
        assert_eq!(from_agy(&answer), expected);
        assert_eq!(from_agy(&json!({"status": "ERROR"})), []);
    }

    #[tokio::test]
    async fn antigravity_is_asked_with_its_own_command() {
        let folder = tempfile::tempdir().expect("folder");
        let program = folder.path().join("agy");
        let says = |answer: &str| {
            std::fs::write(&program, format!("cat <<'END'\n{answer}\nEND\n")).expect("script");
        };
        let launcher = crate::shell::ShellLauncher::Direct {
            program: "/bin/sh".into(),
            args: vec![program.to_string_lossy().into_owned()],
        };
        // Over several lines, too.
        says(
            "{\"status\": \"SUCCESS\", \"command\": {\"name\": \"usage\", \"data\": {\"groups\": [\n\
             {\"name\": \"Gemini Models\", \"buckets\": [\n\
             {\"window\": \"5h\", \"remaining_fraction\": 0.5}]}]}}}",
        );
        let read = super::read_plan(HarnessId::Agy, &launcher).await;
        let mut half = limit("five_hour", 50, 0);
        half.group = "Gemini Models".to_owned();
        assert_eq!(read, Ok(vec![half]));
        let problem = |text: &str, signed_out| {
            let text = text.to_owned();
            Err(PlanProblem { text, signed_out })
        };
        says("{\"status\": \"ERROR\", \"error\": \"try later\"}");
        let read = super::read_plan(HarnessId::Agy, &launcher).await;
        assert_eq!(read, problem("try later", false));
        // Without a sign-in it only complains, and an older one knows no such command.
        for (complaint, text, signed_out) in [
            (
                "Error: Please sign in to view account usage.",
                "Please sign in to view account usage.",
                true,
            ),
            (
                "Error: unexpected argument \"usage\"",
                "unexpected argument \"usage\". An update of Antigravity may help.",
                false,
            ),
            (
                "something else",
                "Antigravity did not say. An update of Antigravity may help.",
                false,
            ),
        ] {
            let script = format!("echo '{complaint}' >&2\nexit 1\n");
            std::fs::write(&program, script).expect("script");
            let read = super::read_plan(HarnessId::Agy, &launcher).await;
            assert_eq!(read, problem(text, signed_out));
        }
    }

    #[test]
    fn a_warning_names_one_limit_and_a_key_has_none() {
        let warning = json!({"rate_limit_info": {
            "status": "allowed_warning", "resetsAt": 1700000000,
            "utilization": 0.854, "rateLimitType": "seven_day_opus",
        }});
        assert_eq!(
            from_event(&warning),
            [limit("seven_day_opus", 85, 1_700_000_000_000)]
        );
        let quiet = json!({"rate_limit_info": {"status": "allowed", "rateLimitType": "five_hour"}});
        assert_eq!(from_event(&quiet), []);
        assert_eq!(from_answer(&json!({"rate_limits": null})), []);
    }

    /// The answers of Claude Code 2.1.358 to each kind of sign-in.
    #[tokio::test]
    async fn claude_is_asked_without_a_message() {
        let folder = tempfile::tempdir().expect("folder");
        let program = folder.path().join("claude");
        // Asked for the second time, it is for its status.
        let asked = folder.path().join("asked");
        let answers = |answer: &str, status: &str| {
            let _ = std::fs::remove_file(&asked);
            let script = format!(
                "[ -e {0} ] && {{ printf '%s\\n' '{status}'; exit 1; }}\ntouch {0}\n\
                 read -r asked\ncase \"$asked\" in *get_usage*) ;; *) exit 1 ;; esac\n\
                 echo '{{\"type\":\"system\",\"subtype\":\"init\"}}'\necho '{answer}'\nread -r end\n",
                asked.display()
            );
            std::fs::write(&program, script).expect("script");
        };
        let usage = |usage: &str| {
            format!(
                "{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"success\",\
                 \"request_id\":\"plan\",\"response\":{usage}}}}}"
            )
        };
        // Read by a shell: a file that was only just written cannot always be run itself.
        let launcher = crate::shell::ShellLauncher::Direct {
            program: "/bin/sh".into(),
            args: vec![program.to_string_lossy().into_owned()],
        };
        let read = || super::read_plan(HarnessId::Claude, &launcher);
        answers(
            &usage(
                r#"{"rate_limits_available":true,"rate_limits":{"five_hour":{"utilization":42,"resets_at":null}}}"#,
            ),
            "",
        );
        assert_eq!(read().await, Ok(vec![limit("five_hour", 42, 0)]));

        let none = r#"{"subscription_type":"max","rate_limits_available":true,"rate_limits":null}"#;
        answers(&usage(none), "");
        let problem = read().await.expect_err("no numbers");
        assert!(problem.text.contains("right now") && !problem.signed_out);

        // With a key, without a sign-in, and with one that may not ask, it says the same.
        let none = r#"{"subscription_type":null,"rate_limits_available":false,"rate_limits":null}"#;
        answers(
            &usage(none),
            "{\n  \"loggedIn\": true,\n  \"authMethod\": \"api_key\"\n}",
        );
        assert_eq!(read().await, Ok(Vec::new()));
        for (status, signed_out) in [
            (r#"{"loggedIn": false, "authMethod": "none"}"#, true),
            (r#"{"loggedIn": true, "authMethod": "claude.ai"}"#, false),
            (r#"{"loggedIn": true, "authMethod": "oauth_token"}"#, false),
        ] {
            answers(&usage(none), status);
            let problem = read().await.expect_err(status);
            assert_eq!(problem.signed_out, signed_out, "{status}");
        }
        answers(
            r#"{"type":"control_response","response":{"subtype":"error","request_id":"plan","error":"Unsupported"}}"#,
            "",
        );
        assert!(read().await.is_err());
    }
}
