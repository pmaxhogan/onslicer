//! Configuration inputs of a part studio or assembly, and the encoded string
//! ("size=0.06+meter;List_abc=_500_mm") the part list, assembly and export
//! endpoints take for one choice of them.
//!
//! A tab with inputs always gets an explicit string naming every input, also
//! when all are at their defaults: without one Onshape uses whatever is
//! selected in the browser. A tab without inputs gets "".
//!
//!   cache/configs/<docId>-<elementId>.json   the inputs, per tab microversion

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::{AppHandle, Manager};

use crate::data::{self, data_path, read_json, write_json};
use crate::model::{check_id, Doc, Element};
use crate::names::{self, cleaned};
use crate::onshape::{api_url, Onshape};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    pub id: String,
    #[serde(deserialize_with = "names::clean")]
    pub name: String,
    #[serde(flatten)]
    pub kind: InputKind,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum InputKind {
    List {
        default: String,
        options: Vec<ListOption>,
    },
    Boolean {
        default: bool,
    },
    Quantity {
        /// In `unit`, like `min` and `max`.
        default: f64,
        min: Option<f64>,
        max: Option<f64>,
        /// As Onshape names it ("millimeter"); "" for a plain number.
        unit: String,
        /// Whole numbers only.
        integer: bool,
    },
    Text {
        default: String,
    },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ListOption {
    /// What Onshape's API calls `option`; the encoded string uses this.
    pub value: String,
    #[serde(deserialize_with = "names::clean")]
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Inputs {
    pub items: Vec<Input>,
    /// Names of inputs of a type this app does not know. They are left out of
    /// the encoded string, so Onshape picks their value.
    #[serde(default, deserialize_with = "names::list")]
    pub unknown: Vec<String>,
}

/// What the user picked, by input id: a list option's value, "true"/"false",
/// a number with an optional unit ("60", "2.5 in"), or text.
pub type Picks = BTreeMap<String, String>;

/// One configuration of a tab.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Configuration {
    /// The encoded string; "" for a tab without inputs.
    pub value: String,
    /// The inputs that differ from their defaults ("wall 2 mm"), "" for none.
    #[serde(default, deserialize_with = "names::clean")]
    pub label: String,
}

// ---------- the API's shape ----------

/// `GET /elements/.../configuration` (`BTConfigurationResponse-2019`).
#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct RawConfiguration {
    configuration_parameters: Vec<RawParameter>,
}

/// `BTMConfigurationParameter-819` and its Enum, Boolean, Quantity and String
/// variants, told apart by `btType`.
#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
struct RawParameter {
    bt_type: String,
    parameter_id: String,
    #[serde(deserialize_with = "names::clean")]
    parameter_name: String,
    default_value: serde_json::Value,
    options: Vec<RawOption>,
    quantity_type: Option<String>,
    range_and_default: Option<RawRange>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
struct RawOption {
    option: String,
    #[serde(deserialize_with = "names::clean")]
    option_name: String,
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
struct RawRange {
    default_value: f64,
    min_value: Option<f64>,
    max_value: Option<f64>,
    units: Option<String>,
}

impl RawConfiguration {
    pub fn inputs(self) -> Inputs {
        let mut out = Inputs::default();
        for p in self.configuration_parameters {
            let name = if p.parameter_name.is_empty() {
                p.parameter_id.clone()
            } else {
                p.parameter_name.clone()
            };
            match p.kind() {
                Some(kind) if !p.parameter_id.is_empty() => out.items.push(Input {
                    id: p.parameter_id,
                    name,
                    kind,
                }),
                _ => out.unknown.push(name),
            }
        }
        out
    }
}

impl RawParameter {
    fn kind(&self) -> Option<InputKind> {
        let text = || self.default_value.as_str().unwrap_or_default().to_string();
        // "BTMConfigurationParameterEnum-105" -> "Enum"
        let kind = self
            .bt_type
            .strip_prefix("BTMConfigurationParameter")?
            .split('-')
            .next()?;
        Some(match kind {
            "Enum" => InputKind::List {
                default: text(),
                options: self
                    .options
                    .iter()
                    .map(|o| ListOption {
                        value: o.option.clone(),
                        name: o.option_name.clone(),
                    })
                    .collect(),
            },
            "Boolean" => InputKind::Boolean {
                default: self.default_value.as_bool().unwrap_or(false),
            },
            "String" => InputKind::Text { default: text() },
            "Quantity" => {
                let r = self.range_and_default.as_ref()?;
                InputKind::Quantity {
                    default: r.default_value,
                    min: r.min_value,
                    max: r.max_value,
                    unit: r.units.clone().unwrap_or_default(),
                    integer: self.quantity_type.as_deref() == Some("INTEGER"),
                }
            }
            _ => return None,
        })
    }
}

// ---------- units ----------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Dimension {
    Length,
    Angle,
}

/// Every spelling Onshape's API accepts, the short form shown to the user, and
/// the size in the unit Onshape encodes with (meter, radian).
const UNITS: &[(&[&str], &str, Dimension, f64)] = &[
    (
        &["millimeter", "millimeters", "mm"],
        "mm",
        Dimension::Length,
        0.001,
    ),
    (
        &["centimeter", "centimeters", "cm"],
        "cm",
        Dimension::Length,
        0.01,
    ),
    (&["meter", "meters", "m"], "m", Dimension::Length, 1.0),
    (
        &["inch", "inches", "in", "\""],
        "in",
        Dimension::Length,
        0.0254,
    ),
    (&["foot", "feet", "ft"], "ft", Dimension::Length, 0.3048),
    (&["yard", "yards", "yd"], "yd", Dimension::Length, 0.9144),
    (
        &["degree", "degrees", "deg"],
        "deg",
        Dimension::Angle,
        std::f64::consts::PI / 180.0,
    ),
    (&["radian", "radians", "rad"], "rad", Dimension::Angle, 1.0),
];

fn unit(name: &str) -> Option<(&'static str, Dimension, f64)> {
    let name = name.to_ascii_lowercase();
    UNITS
        .iter()
        .find(|(names, ..)| names.contains(&name.as_str()))
        .map(|(_, short, dim, size)| (*short, *dim, *size))
}

/// "2.5 in" as (2.5, "in"); the unit is "" when there is none.
fn split_quantity(text: &str) -> Option<(f64, &str)> {
    let text = text.trim();
    let end = text
        .char_indices()
        .find(|(i, c)| {
            // An exponent's "e" belongs to the number only before a digit or sign.
            let exponent = matches!(c, 'e' | 'E')
                && text[i + 1..].starts_with(|n: char| n.is_ascii_digit() || n == '-' || n == '+');
            !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+') || exponent)
        })
        .map_or(text.len(), |(i, _)| i);
    let number: f64 = text[..end].trim().parse().ok()?;
    number
        .is_finite()
        .then_some((number, text[end..].trim_start()))
}

/// Without the noise of a unit conversion: 0.0021000000000000003 -> 0.0021.
fn tidy(x: f64) -> f64 {
    format!("{x:.14e}").parse().unwrap_or(x)
}

// ---------- encoding ----------

/// One input's value, ready to be encoded.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Entry {
    id: String,
    /// As `POST /configurationencodings` takes it, or as it stands in the
    /// encoded string when `known`.
    value: String,
    /// The encoded form is known: seen in Onshape's own answers (booleans,
    /// lengths, angles) or documented (list options). Anything else is left to
    /// Onshape's encoder.
    known: bool,
}

/// `picks` checked against `inputs`, defaults filled in, and the label.
#[derive(Debug, PartialEq)]
struct Resolved {
    entries: Vec<Entry>,
    label: String,
}

impl Resolved {
    /// The encoded string, or None when Onshape has to encode it.
    fn encoded(&self) -> Option<String> {
        self.entries.iter().all(|e| e.known).then(|| {
            let pairs = self.entries.iter().map(|e| format!("{}={}", e.id, e.value));
            pairs.collect::<Vec<_>>().join(";")
        })
    }

    /// For `POST /configurationencodings`, whose values are not encoded.
    fn request(&self) -> serde_json::Value {
        let entries: Vec<_> = self
            .entries
            .iter()
            .map(|e| {
                let value = if e.known {
                    e.value.replace('+', " ")
                } else {
                    e.value.clone()
                };
                json!({ "parameterId": e.id, "parameterValue": value })
            })
            .collect();
        json!({ "parameters": entries })
    }
}

/// Safe in the encoded string without knowing how Onshape escapes there.
fn is_plain(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn resolve(inputs: &Inputs, picks: &Picks) -> Result<Resolved, String> {
    let mut entries = vec![];
    let mut label = vec![];
    for input in &inputs.items {
        let pick = picks.get(&input.id).map(String::as_str);
        let (value, known, shown) = input.resolve(pick)?;
        entries.push(Entry {
            known: known && is_plain(&input.id),
            id: input.id.clone(),
            value,
        });
        if let Some(shown) = shown {
            label.push(format!("{} {shown}", input.name));
        }
    }
    Ok(Resolved {
        entries,
        label: cleaned(&label.join(", ")),
    })
}

impl Input {
    /// (value, whether its encoded form is known, how to show it when it is
    /// not the default).
    fn resolve(&self, pick: Option<&str>) -> Result<(String, bool, Option<String>), String> {
        let bad = |why: String| format!("{}: {why}", self.name);
        match &self.kind {
            InputKind::List { default, options } => {
                let value = pick.unwrap_or(default);
                let name = match options.iter().find(|o| o.value == value) {
                    Some(o) => o.name.clone(),
                    None if value == default => value.to_string(),
                    None => return Err(bad(format!("{value:?} is not one of the options"))),
                };
                let shown = (value != default).then_some(name);
                Ok((value.to_string(), is_plain(value), shown))
            }
            InputKind::Boolean { default } => {
                let on = match pick {
                    None => *default,
                    Some("true") => true,
                    Some("false") => false,
                    Some(other) => return Err(bad(format!("{other:?} is neither true nor false"))),
                };
                let shown = (on != *default).then(|| if on { "on" } else { "off" }.to_string());
                Ok((on.to_string(), true, shown))
            }
            InputKind::Text { default } => {
                let value = pick.unwrap_or(default);
                let shown = (value != default).then(|| value.to_string());
                Ok((value.to_string(), false, shown))
            }
            InputKind::Quantity {
                default,
                min,
                max,
                unit: own,
                integer,
            } => {
                let (number, typed) = match pick {
                    None => (*default, ""),
                    Some(text) => split_quantity(text)
                        .ok_or_else(|| bad(format!("{text:?} is not a number")))?,
                };
                let known_own = unit(own);
                // The number in the input's own unit, for its range.
                let number = if typed.is_empty() || typed.eq_ignore_ascii_case(own) {
                    number
                } else {
                    match (known_own, unit(typed)) {
                        (Some((_, a, size)), Some((_, b, typed_size))) if a == b => {
                            tidy(number * typed_size / size)
                        }
                        _ => return Err(bad(format!("{typed:?} is not a unit it takes"))),
                    }
                };
                if *integer && number.fract() != 0.0 {
                    return Err(bad("takes whole numbers only".into()));
                }
                let short = known_own.map_or(own.as_str(), |(short, ..)| short);
                let show = |x: f64| format!("{x} {short}").trim_end().to_string();
                // A little slack for a limit reached through a conversion.
                let slack = 1e-9 * number.abs().max(1.0);
                if let Some(min) = min.filter(|m| number < m - slack) {
                    return Err(bad(format!("must be at least {}", show(min))));
                }
                if let Some(max) = max.filter(|m| number > m + slack) {
                    return Err(bad(format!("must be at most {}", show(max))));
                }
                let shown = (number != *default).then(|| show(number));
                Ok(match known_own {
                    Some((_, Dimension::Length, size)) => {
                        (format!("{}+meter", tidy(number * size)), true, shown)
                    }
                    Some((_, Dimension::Angle, size)) => {
                        (format!("{}+radian", number * size), true, shown)
                    }
                    None => (format!("{number} {own}").trim_end().into(), false, shown),
                })
            }
        }
    }
}

/// The other way: what an encoded string says about `inputs`. What it does not
/// name is left at its default, and `resolve` checks the rest.
pub fn picks(inputs: &Inputs, encoded: &str) -> Picks {
    let given = encoded.split(';').filter_map(|p| p.split_once('='));
    given
        .filter_map(|(id, value)| {
            let input = inputs.items.iter().find(|i| i.id == id)?;
            let value = match input.kind {
                InputKind::Quantity { .. } => value.replace('+', " "),
                _ => value.to_string(),
            };
            Some((id.to_string(), value))
        })
        .collect()
}

// ---------- fetching ----------

/// cache/configs/<docId>-<elementId>.json
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InputsCache {
    microversion: String,
    inputs: Inputs,
}

fn cache_path(app: &AppHandle, doc: &Doc, el: &Element) -> Result<std::path::PathBuf, String> {
    check_id("document", &doc.id)?;
    check_id("element", &el.id)?;
    data_path(app, &format!("cache/configs/{}-{}.json", doc.id, el.id))
}

/// The cached inputs of the tab as listed in `el`, or None. No API call.
pub async fn peek(app: &AppHandle, doc: &Doc, el: &Element) -> Result<Option<Inputs>, String> {
    let cached: Option<InputsCache> = read_json(&cache_path(app, doc, el)?).await;
    Ok(cached
        .filter(|c| Some(&c.microversion) == el.microversion_id.as_ref())
        .map(|c| c.inputs))
}

/// The configuration inputs of a tab: 1 call per tab microversion. Tabs that
/// cannot have any cost nothing.
pub async fn inputs(app: &AppHandle, doc: &Doc, el: &Element) -> Result<Inputs, String> {
    if !matches!(el.element_type.as_str(), "PARTSTUDIO" | "ASSEMBLY") {
        return Ok(Inputs::default());
    }
    if let Some(inputs) = peek(app, doc, el).await? {
        return Ok(inputs);
    }
    let ws = data::workspace(doc)?;
    // v10: the version whose answer Onshape's configuration guide shows.
    let raw: RawConfiguration = data::fetch_json(
        app,
        &format!(
            "/api/v10/elements/d/{}/w/{ws}/e/{}/configuration",
            doc.id, el.id
        ),
        "configuration",
    )
    .await?;
    let inputs = raw.inputs();
    if let Some(microversion) = el.microversion_id.clone() {
        let cache = InputsCache {
            microversion,
            inputs: inputs.clone(),
        };
        write_json(&cache_path(app, doc, el)?, &cache).await?;
    }
    Ok(inputs)
}

/// Strings Onshape encoded, so the same choice is asked for once per run.
type Encoded = HashMap<(String, String, Vec<Entry>), String>;
static ENCODED: LazyLock<Mutex<Encoded>> = LazyLock::new(Mutex::default);

/// The configuration `picks` stand for; inputs not picked are at their
/// defaults. Costs a call only for inputs whose encoded form is not known.
pub async fn configuration(
    app: &AppHandle,
    doc: &Doc,
    el: &Element,
    picks: &Picks,
) -> Result<Configuration, String> {
    let resolved = resolve(&inputs(app, doc, el).await?, picks)?;
    let value = match resolved.encoded() {
        Some(value) => value,
        None => encode_remotely(app, doc, el, &resolved).await?,
    };
    Ok(Configuration {
        value,
        label: resolved.label,
    })
}

/// The spelled-out defaults of a tab if they are known already. No call.
pub async fn known_defaults(app: &AppHandle, doc: &Doc, el: &Element) -> Option<Configuration> {
    let inputs = peek(app, doc, el).await.ok()??;
    let resolved = resolve(&inputs, &Picks::default()).ok()?;
    Some(Configuration {
        value: resolved.encoded()?,
        label: resolved.label,
    })
}

/// What an export is asked for: `chosen`, or the spelled-out defaults if
/// nothing was. Without any, Onshape takes what its browser page showed last.
pub async fn named<D>(
    chosen: Configuration,
    defaults: impl FnOnce() -> D,
) -> Result<Configuration, String>
where
    D: Future<Output = Result<Configuration, String>>,
{
    if chosen.value.is_empty() {
        defaults().await
    } else {
        Ok(chosen)
    }
}

async fn encode_remotely(
    app: &AppHandle,
    doc: &Doc,
    el: &Element,
    resolved: &Resolved,
) -> Result<String, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Answer {
        encoded_id: String,
    }
    let key = (doc.id.clone(), el.id.clone(), resolved.entries.clone());
    let encoded = || ENCODED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(value) = encoded().get(&key) {
        return Ok(value.clone());
    }
    let url = api_url(&format!(
        "/api/v10/elements/d/{}/e/{}/configurationencodings",
        doc.id, el.id
    ))?;
    let res = app
        .state::<Onshape>()
        .post_json(app, url, &resolved.request())
        .await?;
    let answer: Answer = data::json_answer("configuration", res).await?;
    encoded().insert(key, answer.encoded_id.clone());
    Ok(answer.encoded_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shaped like the example of Onshape's configuration guide, with the
    /// quantity, boolean and string variants as its API schema describes them.
    fn inputs() -> Inputs {
        let raw: RawConfiguration = serde_json::from_str(
            r#"{
              "btType": "BTConfigurationResponse-2019",
              "currentConfiguration": [],
              "configurationParameters": [
                {"btType": "BTMConfigurationParameterEnum-105",
                 "parameterId": "List_a1", "parameterName": "Size",
                 "defaultValue": "Default", "isCosmetic": false,
                 "options": [
                   {"btType": "BTMEnumOption-592", "optionName": "Small", "option": "Default"},
                   {"btType": "BTMEnumOption-592", "optionName": "Extra large", "option": "_XL"}]},
                {"btType": "BTMConfigurationParameterBoolean-2550",
                 "parameterId": "lid", "parameterName": "Lid", "defaultValue": true},
                {"btType": "BTMConfigurationParameterQuantity-1826",
                 "parameterId": "wall", "parameterName": "Wall", "quantityType": "LENGTH",
                 "rangeAndDefault": {"btType": "BTQuantityRange-181", "units": "millimeter",
                   "minValue": 0.8, "maxValue": 10.0, "defaultValue": 2.1}},
                {"btType": "BTMConfigurationParameterQuantity-1826",
                 "parameterId": "tilt", "parameterName": "Tilt", "quantityType": "ANGLE",
                 "rangeAndDefault": {"units": "degree",
                   "minValue": 0.0, "maxValue": 180.0, "defaultValue": 90.0}}
              ]
            }"#,
        )
        .unwrap();
        raw.inputs()
    }

    fn with(kind: InputKind) -> Inputs {
        Inputs {
            items: vec![Input {
                id: "x".into(),
                name: "X".into(),
                kind,
            }],
            unknown: vec![],
        }
    }

    fn picks(pairs: &[(&str, &str)]) -> Picks {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn encoded(pairs: &[(&str, &str)]) -> String {
        resolve(&inputs(), &picks(pairs))
            .unwrap()
            .encoded()
            .unwrap()
    }

    fn error(inputs: &Inputs, pairs: &[(&str, &str)]) -> String {
        resolve(inputs, &picks(pairs)).unwrap_err()
    }

    #[test]
    fn reads_every_documented_input_type() {
        let i = inputs();
        assert!(i.unknown.is_empty());
        let names: Vec<_> = i.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["Size", "Lid", "Wall", "Tilt"]);
        assert_eq!(i.items[1].kind, InputKind::Boolean { default: true });
        assert_eq!(
            i.items[2].kind,
            InputKind::Quantity {
                default: 2.1,
                min: Some(0.8),
                max: Some(10.0),
                unit: "millimeter".into(),
                integer: false,
            }
        );
    }

    #[test]
    fn an_unknown_input_type_is_named_not_dropped_silently() {
        let raw: RawConfiguration = serde_json::from_str(
            r#"{"configurationParameters": [
                {"btType": "BTMConfigurationParameterColor-1", "parameterId": "c",
                 "parameterName": "Paint"},
                {"btType": "BTMConfigurationParameterString-872", "parameterId": "t",
                 "defaultValue": "hi"}]}"#,
        )
        .unwrap();
        let i = raw.inputs();
        assert_eq!(i.unknown, ["Paint"]);
        assert_eq!(i.items[0].name, "t", "an unnamed input goes by its id");
    }

    #[test]
    fn a_tab_without_inputs_has_the_empty_configuration() {
        let r = resolve(&Inputs::default(), &Picks::new()).unwrap();
        assert_eq!(r.encoded().as_deref(), Some(""));
        assert_eq!(r.label, "");
    }

    #[test]
    fn defaults_are_spelled_out() {
        assert_eq!(
            encoded(&[]),
            "List_a1=Default;lid=true;wall=0.0021+meter;tilt=1.5707963267948966+radian"
        );
        assert_eq!(resolve(&inputs(), &Picks::new()).unwrap().label, "");
    }

    #[tokio::test]
    async fn an_export_without_a_choice_names_the_defaults() {
        let defaults = || async {
            let r = resolve(&inputs(), &Picks::new())?;
            Ok(Configuration {
                value: r.encoded().unwrap(),
                label: r.label,
            })
        };
        let nothing = named(Configuration::default(), defaults).await.unwrap();
        assert_eq!(nothing.value, encoded(&[]));
        let chosen = Configuration {
            value: "List_a1=_XL".into(),
            label: "Size Extra large".into(),
        };
        let kept = named(chosen, defaults).await.unwrap();
        assert_eq!(kept.value, "List_a1=_XL");
    }

    #[test]
    fn picks_are_encoded_and_labelled() {
        let p = picks(&[("List_a1", "_XL"), ("lid", "false"), ("wall", "3")]);
        let r = resolve(&inputs(), &p).unwrap();
        assert!(r
            .encoded()
            .unwrap()
            .starts_with("List_a1=_XL;lid=false;wall=0.003+meter;"));
        assert_eq!(r.label, "Size Extra large, Lid off, Wall 3 mm");
    }

    #[test]
    fn an_encoded_string_is_read_back() {
        let chosen = picks(&[
            ("List_a1", "_XL"),
            ("lid", "false"),
            ("wall", "3"),
            ("tilt", "45"),
        ]);
        let r = resolve(&inputs(), &chosen).unwrap();
        let encoded = r.encoded().unwrap();
        let again = super::picks(&inputs(), &encoded);
        assert_eq!(again["wall"], "0.003 meter");
        assert_eq!(resolve(&inputs(), &again).unwrap(), r);
        // Of another version of the tab, or nothing at all.
        assert_eq!(super::picks(&inputs(), "gone=1;default"), Picks::new());
    }

    #[test]
    fn the_same_length_in_any_unit_is_the_same_configuration() {
        let mm = encoded(&[("wall", "2.54")]);
        for same in ["2.54 mm", "0.254cm", "0.1 in", "0.1 Inches", "2.54e-3 m"] {
            assert_eq!(encoded(&[("wall", same)]), mm, "{same}");
        }
        assert_eq!(encoded(&[("wall", "2.1 mm")]), encoded(&[]));
    }

    #[test]
    fn bad_values_are_refused_with_the_input_named() {
        let i = inputs();
        assert_eq!(
            error(&i, &[("wall", "0.5")]),
            "Wall: must be at least 0.8 mm"
        );
        assert_eq!(
            error(&i, &[("wall", "2 cm")]),
            "Wall: must be at most 10 mm"
        );
        assert!(error(&i, &[("wall", "3 deg")]).contains("not a unit"));
        assert!(error(&i, &[("wall", "wide")]).contains("not a number"));
        assert!(error(&i, &[("wall", "")]).contains("not a number"));
        assert!(error(&i, &[("lid", "yes")]).starts_with("Lid: "));
        assert!(error(&i, &[("List_a1", "Extra large")]).contains("not one of the options"));
    }

    #[test]
    fn a_limit_reached_through_a_conversion_is_allowed() {
        assert!(resolve(&inputs(), &picks(&[("wall", "1 cm")])).is_ok());
        assert!(resolve(&inputs(), &picks(&[("tilt", "3.14159265358979 rad")])).is_ok());
    }

    #[test]
    fn onshape_encodes_what_has_no_known_form() {
        let text = with(InputKind::Text {
            default: "a".into(),
        });
        let r = resolve(&text, &picks(&[("x", "b=1; c")])).unwrap();
        assert_eq!(r.encoded(), None);
        assert_eq!(
            r.request(),
            json!({ "parameters": [{ "parameterId": "x", "parameterValue": "b=1; c" }] })
        );
        // Raw for Onshape, one line where it is shown or part of a name.
        let r = resolve(&text, &picks(&[("x", "b\nc")])).unwrap();
        assert_eq!(r.entries[0].value, "b\nc");
        assert_eq!(r.label, "X b c");
        let count = with(InputKind::Quantity {
            default: 4.0,
            min: None,
            max: None,
            unit: String::new(),
            integer: true,
        });
        let r = resolve(&count, &picks(&[("x", "6")])).unwrap();
        assert_eq!((r.encoded(), r.label.as_str()), (None, "X 6"));
        assert_eq!(r.entries[0].value, "6");
        assert!(error(&count, &[("x", "6.5")]).contains("whole numbers"));
    }

    #[test]
    fn known_values_are_sent_unescaped_to_the_encoder() {
        let mut i = inputs();
        i.items.push(Input {
            id: "note".into(),
            name: "Note".into(),
            kind: InputKind::Text {
                default: "n".into(),
            },
        });
        let body = resolve(&i, &Picks::new()).unwrap().request();
        assert_eq!(body["parameters"][2]["parameterValue"], "0.0021 meter");
    }

    #[test]
    fn numbers_split_from_their_unit() {
        assert_eq!(split_quantity(" 2.5 in "), Some((2.5, "in")));
        assert_eq!(split_quantity("-3e-2m"), Some((-0.03, "m")));
        assert_eq!(split_quantity("5"), Some((5.0, "")));
        assert_eq!(split_quantity("mm"), None);
        assert_eq!(split_quantity("1-2"), None);
        assert_eq!(split_quantity("1e999"), None);
    }

    #[test]
    fn the_ui_gets_flat_tagged_inputs() {
        let v = serde_json::to_value(&inputs().items[1]).unwrap();
        assert_eq!(
            v,
            json!({ "id": "lid", "name": "Lid", "kind": "boolean", "default": true })
        );
    }
}
