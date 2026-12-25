//! Running `onslicer-cli`, the program that writes closed project files. This
//! app never writes a `.3mf` itself.

use std::ffi::OsString;
use std::future::Future;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

const TIMEOUT: Duration = Duration::from_secs(300);

pub trait Tool: Sync {
    /// The exit code and the JSON object the tool printed.
    fn run(&self, args: Vec<OsString>)
        -> impl Future<Output = Result<(i32, Value), String>> + Send;
}

pub struct Cli(PathBuf);

impl Cli {
    /// Next to this program, or where `ONSLICER_CLI` says (development).
    pub fn find() -> Result<Self, String> {
        let name = format!("onslicer-cli{}", std::env::consts::EXE_SUFFIX);
        let path = match std::env::var_os("ONSLICER_CLI") {
            Some(path) => PathBuf::from(path),
            None => std::env::current_exe()
                .map_err(|e| format!("cannot find {name}: {e}"))?
                .with_file_name(&name),
        };
        if path.is_file() {
            Ok(Self(path))
        } else {
            Err(format!("{name} is missing, so projects cannot be written"))
        }
    }
}

impl Cli {
    fn command(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.0);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        command
    }

    pub async fn abilities(&self) -> Result<Abilities, String> {
        let run = self.command().arg("--version").output();
        let out = tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .map_err(|_| "the project tool does not answer")?
            .map_err(|e| format!("cannot start the project tool: {e}"))?;
        let version: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        Abilities::of(&version)
    }
}

impl Tool for Cli {
    async fn run(&self, args: Vec<OsString>) -> Result<(i32, Value), String> {
        let out = tokio::time::timeout(TIMEOUT, self.command().args(args).output())
            .await
            .map_err(|_| "the project tool did not finish in 5 minutes")?
            .map_err(|e| format!("cannot start the project tool: {e}"))?;
        let code = out.status.code().unwrap_or(-1);
        match serde_json::from_slice(&out.stdout) {
            Ok(json) => Ok((code, json)),
            Err(_) => {
                let log = String::from_utf8_lossy(&out.stderr);
                let last = log.trim().lines().last().unwrap_or_default().to_string();
                Err(format!("the project tool failed ({code}): {last}"))
            }
        }
    }
}

/// What a version of the tool can do. Its contract only ever grows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Abilities {
    /// Put new parts into an existing project.
    pub add: bool,
    /// Make one object of several parts.
    pub group: bool,
}

impl Abilities {
    pub fn of(version: &Value) -> Result<Self, String> {
        let contract = version["contract"]
            .as_u64()
            .ok_or("the project tool is too old for this version")?;
        Ok(Self {
            add: contract >= 2,
            group: contract >= 2,
        })
    }
}

/// What came of a call. Only `Done` has written anything.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Outcome {
    Done {
        warnings: Vec<String>,
    },
    /// The tool will not do this; why.
    Refused {
        reasons: Vec<String>,
    },
    /// Parts were moved as a whole in Onshape: do they move on the plate too?
    /// Asked again with `--when-moved stay|follow`.
    Moved {
        parts: Vec<Moved>,
    },
    /// Cut parts that changed so much that nobody can say whether the cuts are
    /// still in the right place. Asked again with `--when-unsure apply|skip`.
    Unsure {
        parts: Vec<Unsure>,
    },
    /// Bambu Studio has the project open.
    Open,
    /// The file was saved by something else in the meantime.
    Changed,
    Failed {
        error: String,
    },
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Moved {
    pub mesh_file: String,
    pub cut: bool,
    /// What each answer means, in the tool's words.
    pub stay: String,
    pub follow: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Unsure {
    pub mesh_file: String,
    /// In mm, along x, y and z.
    pub size_before: Vec<f64>,
    pub size_after: Vec<f64>,
    /// The share of the old surface that is still there, 0 to 1.
    pub stayed: Option<f64>,
}

/// The user's answers to the questions, in the tool's words.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Answers {
    pub when_moved: Option<String>,
    pub when_unsure: Option<String>,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// The findings of one of `levels`, with the part each is about.
fn findings(json: &Value, levels: &[&str]) -> Vec<String> {
    let all = json["findings"].as_array();
    all.into_iter()
        .flatten()
        .filter(|f| levels.contains(&f["level"].as_str().unwrap_or_default()))
        .map(|f| match f["name"].as_str() {
            Some(part) => format!("{part}: {}", text(&f["text"])),
            None => text(&f["text"]),
        })
        .collect()
}

/// The links whose parts were left as they were because the user said so.
pub fn skipped(json: &Value) -> Vec<String> {
    let all = json["skipped"].as_array().into_iter().flatten();
    all.map(|s| text(&s["link"])).collect()
}

pub fn outcome(code: i32, json: &Value) -> Outcome {
    let error = || match json["error"].as_str() {
        Some(e) => e.to_string(),
        None => format!("the project tool ended with code {code}"),
    };
    match code {
        0 | 6 => Outcome::Done {
            warnings: findings(json, &["warn"]),
        },
        3 => Outcome::Refused {
            reasons: findings(json, &["refuse"]),
        },
        4 => {
            let moved = json["decision"]["moved"].as_array();
            let parts: Vec<_> = moved
                .into_iter()
                .flatten()
                .map(|m| Moved {
                    mesh_file: text(&m["mesh_file"]),
                    cut: m["cut"].as_bool().unwrap_or(false),
                    stay: text(&m["stay"]),
                    follow: text(&m["follow"]),
                })
                .collect();
            if !parts.is_empty() {
                return Outcome::Moved { parts };
            }
            let sizes = |v: &Value| -> Vec<f64> {
                let all = v.as_array().into_iter().flatten();
                all.filter_map(Value::as_f64).collect()
            };
            let unsure = json["decision"]["unsure"].as_array();
            let parts: Vec<_> = unsure
                .into_iter()
                .flatten()
                .map(|u| Unsure {
                    mesh_file: text(&u["mesh_file"]),
                    size_before: sizes(&u["size_before"]),
                    size_after: sizes(&u["size_after"]),
                    stayed: u["stayed"].as_f64(),
                })
                .collect();
            if parts.is_empty() {
                let error = "the project tool asks something this version does not know".into();
                return Outcome::Failed { error };
            }
            Outcome::Unsure { parts }
        }
        5 => Outcome::Open,
        _ if json["code"] == "project-changed" => Outcome::Changed,
        _ => Outcome::Failed { error: error() },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn exit_codes_say_what_happened() {
        let findings = json!({ "findings": [
            { "level": "info", "text": "old preview" },
            { "level": "warn", "text": "overlaps", "name": "lid.stl" },
            { "level": "refuse", "text": "not found" },
        ]});
        let warnings = vec!["lid.stl: overlaps".to_string()];
        assert_eq!(outcome(6, &findings), Outcome::Done { warnings });
        let reasons = vec!["not found".to_string()];
        assert_eq!(outcome(3, &findings), Outcome::Refused { reasons });
        assert_eq!(outcome(5, &json!({})), Outcome::Open);
        let changed = json!({ "code": "project-changed", "error": "x" });
        assert_eq!(outcome(1, &changed), Outcome::Changed);
        let error = "x".to_string();
        assert_eq!(
            outcome(1, &json!({ "error": "x" })),
            Outcome::Failed { error }
        );
        assert!(matches!(outcome(-1, &json!({})), Outcome::Failed { .. }));
    }

    #[test]
    fn older_tools_can_do_less() {
        let of = |v: Value| Abilities::of(&v);
        assert!(of(json!({})).is_err());
        assert_eq!(of(json!({ "contract": 1 })), Ok(Abilities::default()));
        let new = of(json!({ "contract": 3 })).unwrap();
        assert!(new.add && new.group);
    }

    #[test]
    fn a_question_the_app_cannot_show_is_an_error() {
        let moved = json!({ "mesh_file": "lid.stl", "cut": true, "stay": "s", "follow": "f" });
        let asked = outcome(4, &json!({ "decision": { "moved": [moved] } }));
        let Outcome::Moved { parts } = asked else {
            panic!("{asked:?}")
        };
        assert_eq!((parts[0].cut, parts[0].follow.as_str()), (true, "f"));
        assert!(matches!(outcome(4, &json!({})), Outcome::Failed { .. }));
        let unsure = json!({ "mesh_file": "lid.stl", "size_before": [30, 20, 5.5],
            "size_after": [30, 20, 9], "stayed": 0.4, "reasons": ["x"] });
        let asked = outcome(
            4,
            &json!({ "decision": { "about": "unsure", "unsure": [unsure] } }),
        );
        let Outcome::Unsure { parts } = asked else {
            panic!("{asked:?}")
        };
        assert_eq!(parts[0].size_before, [30.0, 20.0, 5.5]);
        assert_eq!(parts[0].stayed, Some(0.4));
    }
}
