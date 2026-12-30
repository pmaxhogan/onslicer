//! Running `onslicer-cli`, the program that writes closed project files. This
//! app never writes a `.3mf` itself.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::future::Future;
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::sync::LazyLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{watch, OnceCell};

const TIMEOUT: Duration = Duration::from_secs(300);

/// Set when this program ends. A tool that writes on would change a project
/// that the user may have opened again by then.
static ENDING: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::channel(false).0);

/// Stops the tool, and lets no other one start.
pub fn end() {
    ENDING.send_replace(true);
}

async fn ending() {
    let _ = ENDING.subscribe().wait_for(|ending| *ending).await;
}

const CLOSED: &str = "the program was closed before the project tool was done";

/// What `command` printed. It is not running any more when this returns.
async fn output(
    mut command: tokio::process::Command,
    limit: Duration,
    stop: impl Future<Output = ()>,
) -> Result<Output, String> {
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start the project tool: {e}"))?;
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let run = async {
        let (mut stdout, mut stderr) = (vec![], vec![]);
        let read = |e| format!("cannot read what the project tool says: {e}");
        tokio::try_join!(all_of(&mut out, &mut stdout), all_of(&mut err, &mut stderr))
            .map_err(read)?;
        let status = child.wait().await.map_err(read)?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    };
    let stopped = tokio::select! {
        biased;
        () = stop => CLOSED,
        done = run => return done,
        () = tokio::time::sleep(limit) => "the project tool did not finish in 5 minutes",
    };
    let _ = child.kill().await;
    Err(stopped.into())
}

async fn all_of(
    from: &mut Option<impl AsyncRead + Unpin>,
    to: &mut Vec<u8>,
) -> std::io::Result<()> {
    if let Some(from) = from {
        from.read_to_end(to).await?;
    }
    Ok(())
}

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
        if *ENDING.borrow() {
            return Err(CLOSED.into());
        }
        let mut command = self.command();
        command.args(args);
        // Ours ends it, too (`end`), but not when it is killed itself.
        static ABLE: OnceCell<Abilities> = OnceCell::const_new();
        let able = ABLE.get_or_try_init(|| self.abilities()).await;
        if able.is_ok_and(|a| a.parent_pid) {
            command.args(["--parent-pid", &std::process::id().to_string()]);
        }
        let out = output(command, TIMEOUT, ending()).await?;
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
    /// Take an answer to how an old cut is to be read.
    pub reading: bool,
    /// Take an answer to whether a new body is the same part as an old one.
    pub same_part: bool,
    /// Take an answer to whether a part with the name of a linked one is it.
    pub same_name: bool,
    /// End when the program that started it is gone.
    pub parent_pid: bool,
}

const TOO_OLD: &str = "This build's project tool is older than the app expects";

impl Abilities {
    pub fn of(version: &Value) -> Result<Self, String> {
        let contract = version["contract"]
            .as_u64()
            .ok_or("the project tool is too old for this version")?;
        let features = version["features"].as_array();
        let has = |name: &str| features.is_some_and(|all| all.contains(&name.into()));
        Ok(Self {
            add: contract >= 2,
            group: contract >= 2,
            reading: has("reading"),
            same_part: has("same-part"),
            same_name: has("same-name"),
            parent_pid: has("parent-pid"),
        })
    }

    /// What the page offers and this version cannot do.
    fn lacks(self) -> Option<String> {
        let all = [
            (self.add, "add parts to a project"),
            (self.group, "make one object of several parts"),
            (
                self.reading,
                "update a part whose old cut can be read in several ways",
            ),
            (
                self.same_part,
                "update a split part of which one body changed a lot",
            ),
            (
                self.same_name,
                "ask about a part that only has the name of a linked one",
            ),
        ];
        let not: Vec<_> = all.iter().filter(|(can, _)| !can).map(|a| a.1).collect();
        (!not.is_empty()).then(|| format!("{TOO_OLD}: it cannot {}.", not.join(", nor ")))
    }
}

/// Why projects cannot be written, or not everything can be done with them.
pub async fn problem(tool: Result<Cli, String>) -> Option<String> {
    let abilities = match tool {
        Ok(tool) => tool.abilities().await,
        Err(e) => Err(e),
    };
    abilities.map_or_else(Some, Abilities::lacks)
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
    /// still in the right place, asked again with `--when-unsure apply|skip`,
    /// or whose old cut can be read in several ways (`Unsure::unclear`), or
    /// that may be another part now (`Unsure::replaced`), or parts that only
    /// have the name of a linked one (`Unsure::same_name`).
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
    /// Empty when the tool names none.
    pub link: String,
    pub mesh_file: String,
    pub cut: bool,
    /// How far in Onshape, in mm. Empty when it is not known.
    pub by: Vec<f64>,
    /// What each answer means, in the tool's words.
    pub stay: String,
    pub follow: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Unsure {
    pub link: String,
    pub mesh_file: String,
    /// It has to be said where the old cut was, with `--reading`. Before that
    /// `--when-unsure` must not be given: it would take the likely one.
    pub unclear: bool,
    /// What can be answered to that. None: the part cannot be updated.
    pub readings: Vec<Reading>,
    /// Why there is no answer.
    pub stuck: Option<String>,
    /// It has to be said whether they are the same parts, with `--same-part`.
    /// Before that `--when-unsure` must not be given: it would take the likely
    /// ones.
    pub replaced: Vec<Replaced>,
    /// Which question about `replaced` this is, to be named with a yes.
    pub replaced_id: String,
    /// It has to be said of each whether it is the linked part, with
    /// `--same-name`.
    pub same_name: Vec<SameName>,
    /// All that is in doubt, in the tool's codes (`REASONS`).
    pub reasons: Vec<String>,
    /// What the tool says about those of `SAID`.
    pub said: Vec<String>,
    /// How many of the projects from before an update are kept.
    pub backups: Option<u64>,
    /// In mm, along x, y and z.
    pub size_before: Vec<f64>,
    pub size_after: Vec<f64>,
    /// The share of the old surface that is still there, 0 to 1.
    pub stayed: Option<f64>,
}

/// A part that has the name of a linked one, but another shape than that had.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SameName {
    /// Which question this is, to be named with the answer.
    pub id: String,
    pub name: String,
    pub object: String,
    /// In mm. `size_linked` is that of the part when it was linked.
    pub size_here: Vec<f64>,
    pub size_linked: Vec<f64>,
    /// The linked part is in the project as well.
    pub bound: bool,
}

/// A body of a split part that is gone, and the new one in its place.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Replaced {
    pub part: String,
    pub size_before: Vec<f64>,
    pub size_after: Vec<f64>,
}

/// A plane of a cut, in mm where the part has it in Onshape: all points `p` with
/// `normal * p == offset`. The normal points out of the piece.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Plane {
    pub normal: [f64; 3],
    pub offset: f64,
}

impl Plane {
    /// From either side: each of the two pieces of a cut names it from its own.
    fn is_same(&self, other: &Self) -> bool {
        let near = |sign: f64| {
            let mut pairs = self.normal.iter().zip(&other.normal);
            pairs.all(|(a, b)| (a - sign * b).abs() < 1e-4)
                && (self.offset - sign * other.offset).abs() < 0.01
        };
        near(1.0) || near(-1.0)
    }
}

/// One way to read an old cut that nobody recorded.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Reading {
    pub n: u64,
    /// "cut at x = 18.00 mm, part turned by 180 degrees"
    pub text: String,
    pub likely: bool,
    /// The names of the pieces it is about.
    pub pieces: Vec<String>,
    /// Where it is, for a picture. Empty when any of it is not known.
    pub planes: Vec<Plane>,
}

/// The user said that this `SameName` is the linked part.
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct Told {
    pub link: String,
    pub id: String,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct Chosen {
    pub link: String,
    pub n: u64,
}

/// The user's answers to the questions, in the tool's words.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Answers {
    /// For all parts of the call that are not in `moves`.
    pub when_moved: Option<String>,
    /// By link: "stay" or "follow".
    pub moves: BTreeMap<String, String>,
    pub when_unsure: Option<String>,
    /// In the order of the questions.
    pub readings: Vec<Chosen>,
    /// The links of which all of `Unsure::replaced` are the same parts, each
    /// with the `Unsure::replaced_id` that the user has seen. Only the user
    /// says so. When something changed since, the tool asks again.
    pub same_part: BTreeMap<String, String>,
    /// Only what the user said.
    pub same_name: Vec<Told>,
    /// The links of parts that stay as they are.
    pub leave: Vec<String>,
    /// `Updated::project_state` of the question: what the user was asked about.
    pub project_state: Option<String>,
}

impl Answers {
    /// Without anybody to ask.
    pub fn careful() -> Self {
        Self {
            when_unsure: Some("skip".into()),
            ..Self::default()
        }
    }

    /// Whether nobody can be asked, see `careful`.
    pub fn alone(&self) -> bool {
        !self.decided() && self.when_unsure.as_deref() == Some("skip")
    }

    /// Whether the user decided something, which holds for what was asked about
    /// and nothing else.
    pub fn decided(&self) -> bool {
        self.project_state.is_some()
            || self.when_moved.is_some()
            || !self.moves.is_empty()
            || self.when_unsure.as_deref() == Some("apply")
            || !self.readings.is_empty()
            || !self.same_part.is_empty()
            || !self.same_name.is_empty()
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// Refusals where the text of the tool asks for what no user of the page can do.
fn refusal(finding: &Value, said: String) -> String {
    let why = match (finding["code"].as_str(), finding["reason"].as_str()) {
        // The slicer itself can do it.
        (Some("cut-body-added"), _) => {
            return said + " (This part was split. Open the project and update it there.)";
        }
        (Some("old-mesh-differs"), _) | (Some("split-part"), Some("not-in-old-file")) => {
            "It no longer matches the mesh that it was made from"
        }
        // Only for a part in one piece. Sending it again does nothing as long as
        // pieces of a cut from the same file are there.
        (Some("center-unverified"), _) => {
            return "Nothing says where this part was in the file that it was made from, so it \
                    could end up in another place. To update the rest, delete it in the slicer, \
                    save, and update again. It is then gone, with its paint and settings: the \
                    update does not bring it back. Pieces of a cut can stay. If nothing from that \
                    file is left in the project, send the part again instead."
                .into();
        }
        // Also when a whole part of the link is there, which then waits with it.
        (Some("cut-part"), _) => {
            return "It is a piece of a cut, and nothing in the project says how it was cut, so it \
                    cannot be updated. To update the rest, delete all pieces of that cut in the \
                    slicer, save, and update again. They are then gone, with their paint and \
                    settings: the update does not bring them back. If nothing from that file is \
                    left in the project, send the part again instead."
                .into();
        }
        (Some("split-part"), Some("no-old-file")) => "The mesh that it was made from is missing",
        (Some("split-part"), Some("equal-bodies")) => {
            "It is one of several equal bodies of its mesh, and nothing says which one"
        }
        // Only for a part without a guid, as an older version of the slicer saves it.
        (Some("different-part"), _) => {
            return "It changed a lot, and the project does not say for certain that it is this \
                    part. Open the project, save it, close it, and update again."
                .into();
        }
        // Tools before contract 4 give no reason.
        (Some("split-part"), _) => {
            "It was split off from its mesh, and nothing says which body of it this is"
        }
        _ => return said,
    };
    format!(
        "{why}, so it cannot be updated. Delete all its parts and pieces in the slicer, save, and \
         add the part again."
    )
}

/// The part that a finding is about, as the user knows it. About a cut it can
/// name a piece, or only the link or its mesh file.
fn about(json: &Value, finding: &Value) -> Option<String> {
    let named = ["name", "part", "piece"].iter().map(|key| &finding[key]);
    if let Some(name) = named
        .chain([&finding["first"]["name"]])
        .find_map(Value::as_str)
    {
        return Some(name.into());
    }
    let of = finding["file"].as_str()?;
    let lists = ["cuts", "skipped"]
        .iter()
        .filter_map(|key| json[key].as_array());
    let mut entries = lists.flatten();
    let entry = entries.find(|entry| entry["link"] == of || entry["mesh_file"] == of)?;
    entry["mesh_file"].as_str().map(String::from)
}

/// A finding with the part that it is about.
fn line(json: &Value, finding: &Value) -> String {
    let mut said = text(&finding["text"]);
    if finding["level"] == "refuse" {
        said = refusal(finding, said);
    }
    match about(json, finding) {
        Some(part) => format!("{part}: {said}"),
        None => said,
    }
}

/// The findings of one of `levels`, as lines.
fn findings(json: &Value, levels: &[&str]) -> Vec<String> {
    let of_level = |f: &&Value| levels.contains(&f["level"].as_str().unwrap_or_default());
    let list = json["findings"].as_array().into_iter().flatten();
    let list: Vec<_> = list
        .filter(of_level)
        .map(|f| (line(json, f), f["object_name"].as_str()))
        .collect();
    let mut all = vec![];
    for (said, object) in &list {
        // Copies of a part have the same name: only their objects tell them apart.
        let of_others = |(other, of): &(String, Option<&str>)| other == said && of != object;
        let said = match object {
            Some(object) if list.iter().any(of_others) => format!("{object}: {said}"),
            _ => said.clone(),
        };
        if !all.contains(&said) {
            all.push(said);
        }
    }
    all
}

/// A cut that `lines` say something about.
#[derive(Debug, PartialEq)]
pub struct Noted {
    pub link: String,
    pub plane: Option<Plane>,
    pub lines: Vec<String>,
}

/// The links with a cut that a warning is about, and where that is in the new mesh. The
/// place only of a cut that is one flat plane: with more of them nothing says which piece
/// each belongs to, so a picture could show a cut where none is. A part that was only
/// split is in the tool's list, too, without a plane: that is no cut, and nothing else in
/// the answer tells it from one.
pub fn noted_cuts(json: &Value) -> Vec<Noted> {
    let list = |key: &str| json[key].as_array().into_iter().flatten();
    let is_about = |f: &Value, cut: &Value| {
        f["level"] == "warn"
            && f["code"].as_str().is_some_and(|c| c.starts_with("cut-"))
            && f["file"].is_string()
            && (f["file"] == cut["link"] || f["file"] == cut["mesh_file"])
    };
    list("cuts")
        .filter(|cut| cut["planes"].as_array().is_some_and(|p| !p.is_empty()))
        .filter_map(|cut| {
            let mut lines = vec![];
            for said in list("findings").filter(|f| is_about(f, cut)) {
                let said = line(json, said);
                if !lines.contains(&said) {
                    lines.push(said);
                }
            }
            if lines.is_empty() {
                return None;
            }
            let all = planes(&cut["planes"], "offset_after");
            let first = all.first();
            let place = first.filter(|first| all.iter().all(|p| first.is_same(p)));
            Some(Noted {
                link: cut["link"].as_str()?.into(),
                plane: place.cloned(),
                lines,
            })
        })
        .collect()
}

/// About a part that the project still has as it was.
pub const NO_REASON: &str = "the project tool left it as it was and gave no reason";

/// A link of which something was not updated because of a doubt, or because the
/// user said so. The project still has its old entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Skipped {
    pub link: String,
    pub mesh_file: String,
    /// For when nobody was asked. Begins with the mesh file.
    pub why: String,
}

pub fn skipped(json: &Value) -> Vec<Skipped> {
    let all = json["skipped"].as_array().into_iter().flatten();
    all.filter_map(|s| {
        let reason = s["reason"].as_str().unwrap_or_default();
        let why = match reason {
            "same-name-other-shape" => "a part has its name, but may be another one",
            "split-part-left" => "nothing says which body of it a part is",
            "cut-found-by-shape" => "a part looks like a piece of it, but nothing else says so",
            "shared-mesh" => "it shares its mesh with a part that is not linked to it",
            "cut-older-place" => "it may have to move to its place in the newest version",
            "cut-large-change"
            | "cut-body-not-found"
            | "cut-inferred-ambiguous"
            | "cut-reading-undecided"
            | "cut-body-replaced" => "a cut part needs a decision",
            // Of a later tool.
            _ => &match said_of(json, s, reason).join(" ") {
                said if said.is_empty() && reason.is_empty() => NO_REASON.into(),
                said if said.is_empty() => format!("{NO_REASON} ({reason})"),
                said => said,
            },
        };
        let mesh_file = text(&s["mesh_file"]);
        Some(Skipped {
            link: s["link"].as_str()?.into(),
            why: format!("{mesh_file}: {why}"),
            mesh_file,
        })
    })
    .collect()
}

/// What `Unsure` can say. Anything else has to be an error, or it would look
/// like the question about a large change.
const REASONS: [&str; 6] = [
    "cut-large-change",
    "cut-inferred-ambiguous",
    "cut-body-replaced",
    "same-name-other-shape",
    SAID[0],
    SAID[1],
];

/// Those of `REASONS` that are shown in the words of the tool: the entry has no
/// fields that say it. The tool never asks about pieces that are recorded with another
/// file ("cut-record-other-file"), as a call from here names the pieces.
const SAID: [&str; 2] = ["cut-older-place", "cut-found-by-shape"];

/// What the tool says with `code` about the part of `entry`, or with that code at all
/// when nothing says which part it is about.
fn said_of(json: &Value, entry: &Value, code: &str) -> Vec<String> {
    let all = json["findings"].as_array().into_iter().flatten();
    let all: Vec<_> = all.filter(|f| f["code"] == code).collect();
    let is_its = |f: &&&Value| {
        let of = ["file", "link", "mesh_file"].map(|key| &f[key]);
        let its = [&entry["link"], &entry["mesh_file"]];
        of.iter().any(|v| v.is_string() && its.contains(v))
    };
    let its: Vec<_> = all.iter().filter(is_its).copied().collect();
    let mut lines = vec![];
    for finding in if its.is_empty() { all } else { its } {
        let said = text(&finding["text"]);
        if !said.is_empty() && !lines.contains(&said) {
            lines.push(said);
        }
    }
    lines
}

/// All of them or none: with some of its planes a cut would be another one.
fn planes(v: &Value, offset: &str) -> Vec<Plane> {
    let plane = |p: &Value| {
        let normal: Vec<_> = p["normal"]
            .as_array()?
            .iter()
            .filter_map(Value::as_f64)
            .collect();
        Some(Plane {
            normal: normal.try_into().ok()?,
            offset: p[offset].as_f64()?,
        })
    };
    let all = v.as_array().map(|all| all.iter().map(plane).collect());
    all.flatten().unwrap_or_default()
}

/// `json`: the whole result. The tool says its contract in it since it takes an
/// answer to the question.
fn unsure(u: &Value, json: &Value) -> Unsure {
    let current = json["contract"].is_u64();
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let sizes = |v: &Value| list(v).iter().filter_map(Value::as_f64).collect();
    let unclear = list(&u["reasons"]).contains(&"cut-inferred-ambiguous".into());
    let readings: Vec<_> = list(&u["readings"])
        .iter()
        .filter(|r| r["selectable"] == true)
        .filter_map(|r| {
            Some(Reading {
                n: r["n"].as_u64()?,
                text: text(&r["text"]),
                likely: r["used"] == true,
                pieces: list(&r["pieces"]).iter().map(text).collect(),
                planes: planes(&r["planes"], "offset"),
            })
        })
        .collect();
    let replaced: Vec<_> = list(&u["replaced"])
        .iter()
        .map(|r| Replaced {
            part: text(&r["part"]),
            size_before: sizes(&r["size_before"]),
            size_after: sizes(&r["size_after"]),
        })
        .collect();
    let same_name: Vec<_> = list(&u["same_name"])
        .iter()
        .map(|p| SameName {
            id: text(&p["id"]),
            name: text(&p["name"]),
            object: text(&p["object_name"]),
            size_here: sizes(&p["size_here"]),
            size_linked: sizes(&p["size_stored"]),
            bound: u["bound"] == true,
        })
        .collect();
    let stuck = (unclear && readings.is_empty()).then(|| match current {
        true => {
            "It cannot be told how the part was turned, so its cut cannot be made again.".into()
        }
        false => format!("{TOO_OLD}: it cannot be told which cut is the right one."),
    });
    Unsure {
        link: text(&u["link"]),
        mesh_file: text(&u["mesh_file"]),
        unclear,
        readings,
        stuck,
        replaced,
        replaced_id: text(&u["replaced_id"]),
        same_name,
        said: SAID
            .iter()
            .filter(|code| list(&u["reasons"]).iter().any(|r| r == *code))
            .flat_map(|code| match said_of(json, u, code) {
                said if said.is_empty() => vec![format!("in doubt: {code}")],
                said => said,
            })
            .collect(),
        reasons: list(&u["reasons"]).iter().map(text).collect(),
        backups: json["policy"]["keep_backups"].as_u64(),
        size_before: sizes(&u["size_before"]),
        size_after: sizes(&u["size_after"]),
        stayed: u["stayed"].as_f64(),
    }
}

pub fn outcome(code: i32, json: &Value) -> Outcome {
    let error = || {
        let error = match json["error"].as_str() {
            Some(e) => e.to_string(),
            None => format!("the project tool ended with code {code}"),
        };
        // Which parts it passed by, and why.
        let mut lines = vec![error];
        lines.extend(findings(json, &["warn", "ask", "refuse"]));
        lines.join("\n")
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
                    link: text(&m["link"]),
                    mesh_file: text(&m["mesh_file"]),
                    cut: m["cut"].as_bool().unwrap_or(false),
                    by: serde_json::from_value(m["by"].clone()).unwrap_or_default(),
                    stay: text(&m["stay"]),
                    follow: text(&m["follow"]),
                })
                .collect();
            if !parts.is_empty() {
                return Outcome::Moved { parts };
            }
            let all = json["decision"]["unsure"].as_array();
            let all = all.into_iter().flatten();
            let all: Vec<_> = all.collect();
            let parts: Vec<_> = all.iter().map(|u| unsure(u, json)).collect();
            // Every part we name has a link, and the answer goes by it.
            let mute = |p: &Unsure| {
                let replaced = !p.replaced.is_empty();
                let named = !p.same_name.is_empty();
                (p.unclear || replaced || named) && p.link.is_empty()
                    || replaced && p.replaced_id.is_empty()
                    || p.same_name.iter().any(|n| n.id.is_empty())
            };
            // It must not look like the question about a large change.
            let empty = |(u, p): (&&Value, &Unsure)| {
                let reasons = u["reasons"].as_array();
                p.same_name.is_empty()
                    && reasons.is_some_and(|r| r.contains(&"same-name-other-shape".into()))
            };
            let reasons = all.iter().filter_map(|u| u["reasons"].as_array()).flatten();
            let mut reasons = reasons.map(|r| r.as_str().unwrap_or_default());
            let unknown = reasons.find(|r| !REASONS.contains(r));
            let odd = parts.iter().any(mute) || all.iter().zip(&parts).any(empty);
            if parts.is_empty() || odd || unknown.is_some() {
                let what = unknown.map(|r| format!(" ({r})")).unwrap_or_default();
                let mut error =
                    format!("the project tool asks something this version does not know{what}");
                for said in findings(json, &["ask"]) {
                    error += &format!("\n{said}");
                }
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

    #[cfg(unix)]
    #[tokio::test]
    async fn a_tool_that_is_stopped_writes_nothing_more() {
        let dir = crate::files::tests::TempDir::new();
        let run = |script: &str, limit, stop| {
            let mut command = tokio::process::Command::new("/bin/sh");
            command.args(["-c", script]).current_dir(&dir.0);
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            output(command, Duration::from_millis(limit), async move {
                tokio::time::sleep(Duration::from_millis(stop)).await;
            })
        };
        let done = run("echo out; echo err >&2; exit 3", 60_000, 60_000)
            .await
            .unwrap();
        assert_eq!(
            (done.stdout, done.stderr),
            (b"out\n".to_vec(), b"err\n".to_vec())
        );
        assert_eq!(done.status.code(), Some(3));

        // Writes for as long as it lives.
        let slow = "while :; do echo x >> log; done";
        for (limit, stop, why) in [(60_000, 50, "was closed"), (50, 60_000, "5 minutes")] {
            let e = run(slow, limit, stop).await.unwrap_err();
            assert!(e.contains(why), "{e}");
            let size = || std::fs::metadata(dir.0.join("log")).unwrap().len();
            let before = size();
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(size(), before);
        }
    }

    #[test]
    fn what_was_left_alone_is_known_by_its_link() {
        let entry = |link| {
            json!({ "link": link, "mesh_file": "a.stl", "reason": "split-part-left",
            "readings": [], "replaced": [] })
        };
        let left = json!({ "level": "warn", "code": "split-part-left", "name": "a.stl_2", "text": "left" });
        let answer = json!({ "contract": 6, "skipped": [entry(json!("l_1")), entry(json!(null))],
            "findings": [left] });
        let left = skipped(&answer);
        assert_eq!((left.len(), left[0].link.as_str()), (1, "l_1"));
        assert!(left[0].why.starts_with("a.stl: "), "{left:?}");
        let warnings = vec!["a.stl_2: left".to_string()];
        assert_eq!(outcome(6, &answer), Outcome::Done { warnings });
    }

    #[test]
    fn a_part_that_only_has_the_name_is_asked_about() {
        let part = json!({ "id": "7a", "name": "lid.stl", "object_name": "box",
            "size_here": [60, 40, 5], "size_stored": null });
        let mut u = json!({ "link": "l_1", "mesh_file": "lid.stl", "bound": true,
            "reasons": ["same-name-other-shape"], "same_name": [part] });
        let ask = |u: &Value| outcome(4, &json!({ "contract": 6, "decision": { "unsure": [u] } }));
        let Outcome::Unsure { parts } = ask(&u) else {
            panic!("not a question");
        };
        let one = SameName {
            id: "7a".into(),
            name: "lid.stl".into(),
            object: "box".into(),
            size_here: vec![60.0, 40.0, 5.0],
            size_linked: vec![],
            bound: true,
        };
        assert_eq!(parts[0].same_name, [one]);
        // It could not be answered, and must not look like another question.
        for (key, value) in [("link", json!(null)), ("same_name", json!([]))] {
            let mut odd = u.clone();
            odd[key] = value;
            assert!(matches!(ask(&odd), Outcome::Failed { .. }), "{key}");
        }
        u["same_name"][0]["id"] = json!(null);
        assert!(matches!(ask(&u), Outcome::Failed { .. }));
    }

    #[test]
    fn a_doubt_that_only_the_tool_can_put_into_words_comes_with_them() {
        let entry = |link: &str, reasons: &[&str]| json!({ "link": link, "mesh_file": format!("{link}.stl"), "reasons": reasons });
        let asks = |code: &str, about: (&str, &str), text: &str| {
            let mut finding = json!({ "level": "ask", "code": code, "text": text });
            finding[about.0] = about.1.into();
            finding
        };
        let findings = [
            asks(
                "cut-found-by-shape",
                ("file", "l_1.stl"),
                "A has the shape.",
            ),
            asks(
                "cut-found-by-shape",
                ("file", "l_1.stl"),
                "B has the shape.",
            ),
            asks(
                "cut-older-place",
                ("file", "l_2"),
                "As in an older version.",
            ),
            asks("cut-large-change", ("file", "l_2"), "It changed."),
            asks("cut-older-place", ("file", "l_2"), "Look at it."),
        ];
        let unsure = [
            entry("l_1", &["cut-found-by-shape"]),
            entry("l_2", &["cut-large-change", "cut-older-place"]),
            // Nothing says that a finding is about this one, so all are said here.
            entry("l_3", &["cut-older-place"]),
            entry("l_4", &["cut-large-change"]),
        ];
        let answer =
            json!({ "contract": 7, "findings": findings, "decision": { "unsure": unsure } });
        let Outcome::Unsure { parts } = outcome(4, &answer) else {
            panic!("not a question");
        };
        let said: Vec<_> = parts.iter().map(|p| p.said.join(" ")).collect();
        let wanted = [
            "A has the shape. B has the shape.",
            "As in an older version. Look at it.",
            "As in an older version. Look at it.",
            "",
        ];
        assert_eq!(said, wanted);
        assert_eq!(parts[1].reasons, ["cut-large-change", "cut-older-place"]);
        // It is never without any words.
        let mute = json!({ "decision": { "unsure": [entry("l_1", &["cut-older-place"])] } });
        let Outcome::Unsure { parts } = outcome(4, &mute) else {
            panic!("not a question");
        };
        assert_eq!(parts[0].said, ["in doubt: cut-older-place"]);
    }

    #[test]
    fn what_a_later_tool_says_is_shown_in_its_words() {
        let finding = |level: &str| json!({ "level": level, "code": "new", "file": "a.stl", "text": "Look at it." });
        let entry =
            json!({ "link": "l_1", "mesh_file": "a.stl", "reasons": ["new"], "reason": "new" });
        let asked = json!({ "findings": [finding("ask")], "decision": { "unsure": [entry] } });
        let Outcome::Failed { error } = outcome(4, &asked) else {
            panic!("not an error");
        };
        assert!(
            error.ends_with("does not know (new)\nLook at it."),
            "{error}"
        );
        let why = |findings: &[Value]| {
            skipped(&json!({ "skipped": [entry], "findings": findings }))[0]
                .why
                .clone()
        };
        assert_eq!(why(&[finding("warn")]), "a.stl: Look at it.");
        assert_eq!(why(&[]), format!("a.stl: {NO_REASON} (new)"));
        let mute = json!({ "skipped": [{ "link": "l_1", "mesh_file": "a.stl" }] });
        assert_eq!(skipped(&mute)[0].why, format!("a.stl: {NO_REASON}"));
        // An error can say which parts were passed by.
        let error = "no part\nLook at it.".to_string();
        let failed = json!({ "error": "no part", "findings": [finding("warn")] });
        assert_eq!(outcome(1, &failed), Outcome::Failed { error });
    }

    #[test]
    fn why_a_file_was_left_is_said_for_each_reason_that_the_tool_has() {
        for (reason, said) in [
            ("same-name-other-shape", "has its name"),
            ("split-part-left", "which body"),
            ("cut-found-by-shape", "looks like a piece"),
            ("shared-mesh", "shares its mesh"),
            ("cut-older-place", "newest version"),
            ("cut-large-change", "needs a decision"),
        ] {
            let entry = json!({ "link": "l_1", "mesh_file": "a.stl", "reason": reason });
            let left = skipped(&json!({ "contract": 7, "skipped": [entry] }));
            assert!(left[0].why.starts_with("a.stl: "), "{left:?}");
            assert!(left[0].why.contains(said), "{left:?}");
        }
    }

    #[test]
    fn a_question_says_how_many_projects_are_kept() {
        let body = json!({ "part": "a_2", "size_before": [], "size_after": [] });
        let asked =
            json!({ "link": "l_1", "mesh_file": "a.stl", "replaced_id": "0f", "replaced": [body] });
        let named = json!({ "link": "l_2", "mesh_file": "b.stl", "same_name": [{ "id": "7a" }],
            "reasons": ["same-name-other-shape"] });
        let mut answer = json!({ "contract": 5, "decision": { "unsure": [asked, named] } });
        for (policy, kept) in [(json!(null), None), (json!({ "keep_backups": 3 }), Some(3))] {
            answer["policy"] = policy;
            let Outcome::Unsure { parts } = outcome(4, &answer) else {
                panic!("not a question");
            };
            assert_eq!([parts[0].backups, parts[1].backups], [kept, kept]);
        }
    }

    #[test]
    fn a_part_that_is_not_named_for_certain_is_refused_with_a_way_out() {
        let text = "name the part with --part guid:<guid>";
        let no =
            json!({ "level": "refuse", "code": "different-part", "name": "a.stl", "text": text });
        let Outcome::Refused { reasons } = outcome(3, &json!({ "findings": [no] })) else {
            panic!("not refused");
        };
        assert!(reasons[0].starts_with("a.stl: It changed a lot"));
        assert!(reasons[0].contains("Open the project, save it"));
    }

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
    fn a_refused_split_part_says_what_can_be_done() {
        let why = |code: &str, reason: Option<&str>| {
            let finding = json!({ "level": "refuse", "code": code, "reason": reason, "text": "no",
                "name": "a.stl" });
            match outcome(3, &json!({ "findings": [finding] })) {
                Outcome::Refused { reasons } => reasons.join(""),
                other => panic!("{other:?}"),
            }
        };
        let added = why("cut-body-added", None);
        assert!(added.starts_with("a.stl: no") && added.contains("Open the project"));
        for (code, reason, said) in [
            ("split-part", Some("no-old-file"), "is missing"),
            ("split-part", Some("not-in-old-file"), "no longer matches"),
            ("old-mesh-differs", None, "no longer matches"),
            ("split-part", Some("equal-bodies"), "equal bodies"),
            ("split-part", None, "which body"),
            ("split-part", Some("of a later tool"), "which body"),
        ] {
            let text = why(code, reason);
            assert!(text.starts_with("a.stl: ") && text.contains(said), "{text}");
            assert!(text.contains("add the part again"), "{text}");
        }
        let lost = why("center-unverified", None);
        assert!(lost.starts_with("a.stl: Nothing says where"), "{lost}");
        assert!(lost.contains("delete it in the slicer, save, and update again."));
        assert!(lost.contains("the update does not bring it back"));
        assert!(lost.contains("send the part again"));
        let piece = why("cut-part", None);
        assert!(
            piece.starts_with("a.stl: It is a piece of a cut"),
            "{piece}"
        );
        assert!(
            piece.contains("delete all pieces of that cut in the slicer, save, and update again.")
        );
        assert!(piece.contains("the update does not bring them back"));
        assert!(piece.contains("send the part again"));
        assert_eq!(why("cut-bodies-merged", None), "a.stl: no");
        // Later tools only warn of it: they have done it themselves.
        let added = json!({ "level": "warn", "code": "cut-body-added", "text": "new" });
        let warnings = vec!["new".to_string()];
        assert_eq!(
            outcome(0, &json!({ "contract": 4, "findings": [added] })),
            Outcome::Done { warnings }
        );
    }

    #[test]
    fn a_warning_names_its_part_once() {
        let warn = |mut about: Value| {
            about["level"] = "warn".into();
            about["text"] = "w".into();
            about
        };
        let said = findings(
            &json!({ "cuts": [{ "link": "l_0", "mesh_file": "lid.stl" }],
                "skipped": [{ "link": "l_1", "mesh_file": "pin.stl" },
                    { "link": "l_3", "mesh_file": "nut.stl" }], "findings": [
                warn(json!({ "name": "a.stl", "part": 0 })),
                warn(json!({ "file": "l_0", "piece": "lid.stl", "part": "lid.stl_2" })),
                warn(json!({ "file": "l_0", "piece": "lid.stl_A" })),
                warn(json!({ "file": "l_0" })),
                warn(json!({ "file": "l_1" })),
                warn(json!({ "file": "nut.stl" })),
                warn(json!({ "first": { "name": "b.stl" }, "second": { "name": "b.stl" } })),
                warn(json!({ "name": "a.stl", "part": 1 })),
                warn(json!({ "file": "l_2" })),
            ] }),
            &["warn"],
        );
        let names = [
            "a.stl",
            "lid.stl_2",
            "lid.stl_A",
            "lid.stl",
            "pin.stl",
            "nut.stl",
            "b.stl",
        ];
        let mut expected: Vec<_> = names.iter().map(|n| format!("{n}: w")).collect();
        expected.push("w".into());
        assert_eq!(said, expected);
    }

    /// Copies of a part have the same name and get the same text.
    #[test]
    fn a_warning_about_two_objects_is_said_of_each() {
        let left = |object: Option<&str>| {
            let mut finding = json!({ "level": "warn", "name": "lid.stl", "text": "left" });
            if let Some(object) = object {
                finding["object_name"] = object.into();
            }
            finding
        };
        let said = |all: &[Value]| findings(&json!({ "findings": all }), &["warn"]);
        // Nothing says that these are two.
        assert_eq!(said(&[left(None), left(None)]), ["lid.stl: left"]);
        assert_eq!(said(&[left(Some("box")), left(Some("box"))]).len(), 1);
        let two = said(&[left(Some("box")), left(Some("lamp"))]);
        assert_eq!(two.len(), 2, "{two:?}");
        assert!(two[0].contains("box") && two[1].contains("lamp"), "{two:?}");
    }

    #[test]
    fn older_tools_can_do_less() {
        let of = |v: Value| Abilities::of(&v);
        assert!(of(json!({})).is_err());
        assert_eq!(of(json!({ "contract": 1 })), Ok(Abilities::default()));
        let two = of(json!({ "contract": 2 })).unwrap();
        assert!(two.add && two.group);
        let said = two.lacks().unwrap();
        assert!(said.contains("older than the app expects"), "{said}");
        assert!(
            said.contains("old cut") && !said.contains("add parts"),
            "{said}"
        );
        let new =
            of(json!({ "contract": 6, "features": ["reading", "same-part", "same-name", "x"] }));
        assert_eq!(new.unwrap().lacks(), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_tool_that_is_too_old_is_told_at_the_start() {
        // Files of this repo: macOS checks each new program, so a test makes none.
        let programs = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs");
        let of = |name: &str| problem(Ok(Cli(programs.join(name))));
        let old = of("tool-old.sh").await.unwrap();
        assert!(old.contains("older than the app expects"), "{old}");
        assert_eq!(of("tool-new.sh").await, None);
        assert!(of("tool-silent.sh").await.is_some());
        assert_eq!(problem(Err("missing".into())).await, Some("missing".into()));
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
            "size_after": [30, 20, 9], "stayed": 0.4, "reasons": ["cut-large-change"] });
        let asked = outcome(
            4,
            &json!({ "decision": { "about": "unsure", "unsure": [unsure] } }),
        );
        let Outcome::Unsure { parts } = asked else {
            panic!("{asked:?}")
        };
        assert_eq!(parts[0].size_before, [30.0, 20.0, 5.5]);
        assert_eq!(parts[0].stayed, Some(0.4));
        assert!(!parts[0].unclear);
        // It would look like the question about a large change.
        for reasons in [json!(["x"]), json!(["cut-large-change", "x"])] {
            let mut odd = unsure.clone();
            odd["reasons"] = reasons;
            let Outcome::Failed { error } = outcome(4, &json!({ "decision": { "unsure": [odd] } }))
            else {
                panic!("not an error")
            };
            assert!(error.contains("(x)"), "{error}");
        }
    }

    #[test]
    fn a_question_without_an_answer_says_why() {
        let unsure = json!({ "link": "l_0", "reasons": ["cut-inferred-ambiguous"],
            "readings": [{ "n": 1, "text": "x", "used": true }] });
        let why = |mut result: Value| {
            result["decision"] = json!({ "unsure": [unsure] });
            match outcome(4, &result) {
                Outcome::Unsure { parts } => parts[0].stuck.clone().unwrap(),
                other => panic!("{other:?}"),
            }
        };
        assert!(why(json!({ "contract": 3 })).contains("turned"));
        assert!(why(json!({})).contains("older than the app expects"));
    }

    #[test]
    fn a_reading_says_where_its_planes_are_or_nothing_of_it() {
        let plane = |x: Value, offset: Value| json!({ "normal": [x, 0, 1], "offset": offset });
        let good = Plane {
            normal: [0.5, 0.0, 1.0],
            offset: -3.25,
        };
        let one = plane(json!(0.5), json!(-3.25));
        assert_eq!(planes(&json!([one]), "offset"), [good]);
        assert_eq!(planes(&json!([one, one]), "offset").len(), 2);
        for odd in [
            json!(null),
            json!([]),
            json!([one, plane(json!("x"), json!(1))]),
            json!([one, plane(json!(1), json!(null))]),
            json!([one, { "normal": [0, 0, 1, 0], "offset": 1 }]),
            json!([null]),
        ] {
            assert_eq!(planes(&odd, "offset"), [], "{odd}");
        }
    }

    #[test]
    fn a_warning_about_a_cut_says_where_that_is() {
        let plane = |x: f64, after: f64| json!({ "normal": [x, 0.0, 0.0], "offset_before": 1.0, "offset_after": after });
        let warned = json!({ "level": "warn", "code": "cut-inferred-cut", "file": "l_0", "text": "read off" });
        let found = |planes: Value, finding: &Value| {
            noted_cuts(&json!({
                "cuts": [{ "link": "l_0", "mesh_file": "lid.stl", "planes": planes }],
                "findings": [finding],
            }))
        };
        let good = Plane {
            normal: [1.0, 0.0, 0.0],
            offset: 5.0,
        };
        let noted = |plane: Option<&Plane>| {
            [Noted {
                link: "l_0".into(),
                plane: plane.cloned(),
                lines: vec!["lid.stl: read off".into()],
            }]
        };
        let (there, without_place) = (noted(Some(&good)), noted(None));
        let one = json!([plane(1.0, 5.0)]);
        assert_eq!(found(one.clone(), &warned), there);
        // Each of two pieces names it, from its own side.
        let both = json!([plane(1.0, 5.0), plane(-0.999_999_9, -5.000_001)]);
        assert_eq!(found(both, &warned), there);
        let mut by_file = warned.clone();
        by_file["file"] = "lid.stl".into();
        assert_eq!(found(one.clone(), &by_file), there);

        for planes in [
            json!([plane(1.0, 5.0), plane(1.0, 6.0)]),
            // Two cuts that face each other.
            json!([plane(1.0, 5.0), plane(-1.0, 5.0)]),
            json!([plane(1.0, 5.0), { "normal": [0, 1, 0], "offset_after": 5 }]),
            json!([plane(1.0, 5.0), { "normal": [1, 0, 0], "offset_after": null }]),
        ] {
            assert_eq!(found(planes.clone(), &warned), without_place, "{planes}");
        }
        // A part that was split has no plane, and was never cut.
        for code in ["cut-body-added", "cut-inferred-split"] {
            let mut split = warned.clone();
            split["code"] = code.into();
            for planes in [json!([]), json!(null)] {
                assert_eq!(found(planes, &split), [], "{code}");
            }
        }
        for (key, value) in [("level", "info"), ("code", "paint-lost"), ("file", "l_1")] {
            let mut other = warned.clone();
            other[key] = value.into();
            assert_eq!(found(one.clone(), &other), [], "{other}");
        }

        // Word for word as in the warnings, and only those about this cut.
        let answer = json!({
            "cuts": [
                { "link": "l_0", "mesh_file": "lid.stl", "planes": one },
                { "link": "l_1", "mesh_file": "pin.stl", "planes": one },
            ],
            "findings": [
                warned,
                { "level": "warn", "text": "paint is lost", "file": "l_0" },
                { "level": "warn", "code": "cut-connector", "file": "l_0", "name": "lid_A",
                    "text": "near the edge" },
                warned,
                { "level": "warn", "code": "cut-connector", "file": "l_1", "text": "other" },
            ],
        });
        let lines = |i: usize| noted_cuts(&answer)[i].lines.clone();
        assert_eq!(lines(0), ["lid.stl: read off", "lid_A: near the edge"]);
        assert_eq!(lines(1), ["pin.stl: other"]);
        let Outcome::Done { warnings } = outcome(6, &answer) else {
            panic!("not done");
        };
        assert!([lines(0), lines(1)]
            .concat()
            .iter()
            .all(|l| warnings.contains(l)));
    }

    #[test]
    fn only_readings_that_can_be_chosen_are_offered() {
        let reading = |n: u64, selectable: Value| {
            json!({ "n": n, "text": "cut at x = 1.00 mm", "used": n == 3,
                "selectable": selectable, "pieces": ["bar_A", "bar_B"] })
        };
        let asked = |link: Value| {
            let readings = [
                reading(1, json!(false)),
                reading(2, json!(true)),
                reading(3, json!(true)),
                reading(4, Value::Null),
            ];
            let unsure = json!({ "link": link, "mesh_file": "bar.stl", "readings": readings,
                "reasons": ["cut-large-change", "cut-inferred-ambiguous"] });
            outcome(
                4,
                &json!({ "contract": 3, "decision": { "unsure": [unsure] } }),
            )
        };
        let Outcome::Unsure { parts } = asked(json!("l_0")) else {
            panic!("not a question")
        };
        assert!(parts[0].unclear);
        let offered: Vec<_> = parts[0].readings.iter().map(|r| (r.n, r.likely)).collect();
        assert_eq!(offered, [(2, false), (3, true)]);
        assert_eq!(parts[0].readings[0].pieces, ["bar_A", "bar_B"]);
        assert_eq!(parts[0].stuck, None);
        // The answer could not say for which part it is.
        assert!(matches!(asked(Value::Null), Outcome::Failed { .. }));
    }
}
