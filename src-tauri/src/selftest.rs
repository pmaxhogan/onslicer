//! Headless end-to-end check against the real Onshape account. Runs instead of
//! the UI when ONSLICER_SELFTEST=1 (or =waf for the firewall check alone,
//! which needs no sign-in): prints one JSON line to stdout, writes
//! selftest-result.json in the app data dir, exits 0 on success and 1 on
//! failure. Never launches a slicer.

use std::io::Write;

use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::data;
use crate::model::{export_key, Doc, Element, ExportTarget, Part, Refresh, TabNode};
use crate::onshape::Onshape;
use crate::settings;
use crate::waf;

pub const ENV_VAR: &str = "ONSLICER_SELFTEST";

pub fn requested() -> bool {
    matches!(std::env::var(ENV_VAR).as_deref(), Ok("1" | "waf"))
}

fn waf_only() -> bool {
    std::env::var(ENV_VAR).as_deref() == Ok("waf")
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
struct Step {
    name: &'static str,
    ok: bool,
    detail: String,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
struct Report {
    started_at: String,
    steps: Vec<Step>,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    api_calls: u64,
    finished_at: String,
}

/// Runs the selftest, reports it and exits the process.
pub async fn run_and_exit(app: AppHandle) {
    let mut report = Report {
        started_at: settings::now_iso(),
        steps: Vec::new(),
        ok: false,
        error: None,
        api_calls: 0,
        finished_at: String::new(),
    };
    match steps(&app, &mut report.steps).await {
        Ok(()) => report.ok = report.steps.iter().all(|s| s.ok),
        Err(e) => report.error = Some(e),
    }
    report.api_calls = app.state::<Onshape>().session_calls();
    report.finished_at = settings::now_iso();

    let line = serde_json::to_string(&report)
        .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":\"{e}\"}}"));
    let mut stdout = std::io::stdout();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
    let mut code = if report.ok { 0 } else { 1 };
    if let Err(e) = write_result(&app, &report) {
        eprintln!("selftest: {e}");
        code = 1;
    }
    // The call counter autosaves on a debounce that exiting now would cut short.
    if report.api_calls > 0 {
        if let Err(e) = settings::flush(&app) {
            eprintln!("selftest: {e}");
        }
    }
    std::process::exit(code);
}

fn write_result(app: &AppHandle, report: &Report) -> Result<(), String> {
    let path = data::data_path(app, "selftest-result.json")?;
    let json = serde_json::to_vec_pretty(report).map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, json).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

async fn steps(app: &AppHandle, out: &mut Vec<Step>) -> Result<(), String> {
    let mut step = |name: &'static str, ok: bool, detail: String| {
        out.push(Step { name, ok, detail });
    };

    if waf_only() {
        let res = waf::cookie_selfcheck(app).await;
        step("waf-cookie", res.is_ok(), res.unwrap_or_else(|e| e));
        let res = waf::selfcheck(app, app.state::<Onshape>().client()).await;
        step("waf", res.is_ok(), res.unwrap_or_else(|e| e));
        return Ok(());
    }

    let docs = data::get_docs(app, Refresh::Normal).await?;
    let n = docs.data.items.len();
    step(
        "docs",
        n > 0,
        format!("{n} docs, fromCache={}", docs.from_cache),
    );
    let doc = docs
        .data
        .items
        .iter()
        .find(|d| {
            // ONSLICER_SELFTEST_DOC picks another document by id or name.
            let want = std::env::var("ONSLICER_SELFTEST_DOC");
            let want = want.as_deref().unwrap_or("button holders");
            d.id == want || d.name == want
        })
        .or(docs.data.items.first())
        .cloned()
        .ok_or("no documents")?;

    let thumb = data::get_thumb(app, &doc).await?;
    let png = thumb.as_deref().is_some_and(|b| b.starts_with(b"\x89PNG"));
    step(
        "thumb",
        png,
        match &thumb {
            Some(b) => format!("{} bytes, png={png}", b.len()),
            None => "no thumbnail".into(),
        },
    );

    let els = data::get_elements(app, &doc, Refresh::Normal).await?;
    step(
        "elements",
        !els.data.items.is_empty(),
        els.data
            .items
            .iter()
            .map(|e| format!("{}:{}", e.name, e.element_type))
            .collect::<Vec<_>>()
            .join(", "),
    );
    step(
        "folders",
        els.data.tree.is_some(),
        match &els.data.tree {
            Some(tree) => describe_tree(tree, &els.data.items),
            None => "folder fetch failed".into(),
        },
    );
    step(
        "no-3mf-blobs",
        !els.data
            .items
            .iter()
            .any(|e| e.name.to_ascii_lowercase().ends_with(".3mf")),
        "stale 3mf blobs hidden".into(),
    );

    let ps: Element = els
        .data
        .items
        .iter()
        .find(|e| e.element_type == "PARTSTUDIO")
        .cloned()
        .ok_or("no part studio in the test document")?;
    let parts = data::get_parts(app, &doc, &ps.id, true).await?;
    step(
        "parts",
        !parts.data.items.is_empty(),
        parts
            .data
            .items
            .iter()
            .map(|p| format!("{}({})", p.name, p.body_type))
            .collect::<Vec<_>>()
            .join(", "),
    );
    let is_png = |b: &Option<Vec<u8>>| b.as_deref().is_some_and(|b| b.starts_with(b"\x89PNG"));
    let tab_thumb = data::get_item_thumb(app, &doc, &ps, None).await?;
    step(
        "tab-thumb",
        is_png(&tab_thumb),
        format!("{} bytes", tab_thumb.as_ref().map_or(0, Vec::len)),
    );
    let part_thumb = match parts.data.items.first() {
        Some(p) => data::get_item_thumb(app, &doc, &ps, Some(p)).await?,
        None => None,
    };
    step(
        "part-thumb",
        is_png(&part_thumb),
        format!("{} bytes", part_thumb.as_ref().map_or(0, Vec::len)),
    );
    let solid = parts
        .data
        .items
        .iter()
        .find(|p| p.body_type == "solid")
        .or(parts.data.items.first())
        .cloned();
    let key = export_key(
        &doc.id,
        &ps.id,
        solid.as_ref().map(|p| p.part_id.as_str()),
        None,
    );
    let res = data::save(
        app,
        &ExportTarget {
            doc: doc.clone(),
            el: ps.clone(),
            part: solid,
            configuration: None,
        },
    )
    .await?;
    step(
        "export",
        res.bytes > 100,
        format!("{} bytes -> {}", res.bytes, res.file),
    );
    // Nothing changed since that export, so its Save button must not be yellow.
    let check = data::check_exports(app).await?;
    step(
        "change-check",
        check.docs.is_some() && !check.stale.contains(&key),
        format!(
            "{} stale target(s), just-exported {key} fresh",
            check.stale.len()
        ),
    );

    // Auto-save rebuilds the target from the export record and saves it again.
    let again = data::resave(app, &key).await?;
    step(
        "resave",
        again.file == res.file && again.bytes > 100,
        format!("{} bytes -> {}", again.bytes, again.file),
    );

    // Cache invalidation: a plain elements refresh keeps the parts cache of an
    // unchanged part studio (same microversionId); a full refresh drops it.
    let parts_cache = data::parts_path(app, &doc.id, &ps.id)?;
    let existed_before = parts_cache.is_file();
    let refreshed = data::get_elements(app, &doc, Refresh::Normal).await?;
    let kept_after_refresh = parts_cache.is_file();
    let has_mv = refreshed
        .data
        .items
        .iter()
        .find(|e| e.id == ps.id)
        .is_some_and(|e| e.microversion_id.is_some());
    data::get_elements(app, &doc, Refresh::Full).await?;
    let kept_after_full = parts_cache.is_file();
    step(
        "cache-invalidation",
        existed_before && has_mv && kept_after_refresh && !kept_after_full,
        format!(
            "parts cache before={existed_before} mv={has_mv} after-refresh={kept_after_refresh} after-full={kept_after_full}"
        ),
    );

    // Blob export (different endpoint + extension inference). 3MF blobs are
    // hidden from the UI, so reach one via the unfiltered cached element list.
    let raw = data::raw_elements(app, &doc.id)
        .await?
        .ok_or("elements cache missing")?;
    let blob = raw.items.into_iter().find(|e| {
        let name = e.name.to_ascii_lowercase();
        e.element_type == "BLOB" && (name.ends_with(".stl") || name.ends_with(".3mf"))
    });
    match blob {
        Some(el) => {
            let res = data::save(
                app,
                &ExportTarget {
                    doc: doc.clone(),
                    el,
                    part: None,
                    configuration: None,
                },
            )
            .await?;
            step(
                "blob-export",
                res.bytes > 100 && (res.file.ends_with(".stl") || res.file.ends_with(".3mf")),
                format!("{} bytes -> {}", res.bytes, res.file),
            );
        }
        None => step(
            "blob-export",
            true,
            "no blob element available to test (skipped)".into(),
        ),
    }

    // Assembly export (translation: start, poll, download). Candidates come
    // from cached element lists, test document first; an empty assembly fails
    // after 1 call, so try a few.
    let mut candidates = vec![];
    for d in std::iter::once(&doc).chain(docs.data.items.iter().filter(|d| d.id != doc.id)) {
        if let Some(els) = data::raw_elements(app, &d.id).await? {
            for e in els
                .items
                .into_iter()
                .filter(|e| e.element_type == "ASSEMBLY")
            {
                candidates.push((d.clone(), e));
            }
        }
        if candidates.len() >= 3 {
            break;
        }
    }
    let mut tried = vec![];
    let mut done = None;
    for (d, el) in candidates.into_iter().take(3) {
        let key = export_key(&d.id, &el.id, None, None);
        let label = format!("{}/{}", d.name, el.name);
        let target = ExportTarget {
            doc: d,
            el,
            part: None,
            configuration: None,
        };
        match data::save(app, &target).await {
            Ok(res) => {
                done = Some((label, key, res));
                break;
            }
            Err(e) => tried.push(format!("{label}: {e}")),
        }
    }
    match done {
        Some((label, key, res)) => {
            let bytes = std::fs::read(&res.file).map_err(|e| e.to_string())?;
            let size = stl_size(&bytes);
            step(
                "assembly-export",
                size.is_some_and(|s| s.iter().all(|v| *v > 0.1 && *v < 5000.0)),
                format!(
                    "{label}: {} bytes, size mm {size:?} -> {} (skipped: {tried:?})",
                    res.bytes, res.file
                ),
            );
            let check = data::check_exports(app).await?;
            step(
                "assembly-change-check",
                !check.stale.contains(&key),
                format!("just-exported {key} fresh"),
            );
        }
        None => step(
            "assembly-export",
            tried.is_empty(),
            format!("no assembly exported: {tried:?}"),
        ),
    }

    // Single assembly instances: two instances of one part in different
    // configurations must export different geometry (proves the configuration
    // reaches Onshape). Else any one instance. Lists cost 1+ call each.
    let mut assemblies = vec![];
    for d in std::iter::once(&doc).chain(docs.data.items.iter().filter(|d| d.id != doc.id)) {
        if let Some(els) = data::raw_elements(app, &d.id).await? {
            for e in els
                .items
                .into_iter()
                .filter(|e| e.element_type == "ASSEMBLY")
            {
                assemblies.push((d.clone(), e));
            }
        }
    }
    let mut any = None;
    let mut pair = None;
    for (d, el) in assemblies.into_iter().take(8) {
        let Ok(items) = data::get_asm_items(app, &d, &el.id, true).await else {
            continue;
        };
        let items = items.data.items;
        let configured = items.iter().enumerate().find_map(|(i, a)| {
            let sa = a.source.as_ref()?;
            items[i + 1..].iter().find_map(|b| {
                let sb = b.source.as_ref()?;
                let same_part = (&sa.document_id, &sa.element_id, &sa.part_id)
                    == (&sb.document_id, &sb.element_id, &sb.part_id);
                (same_part && sa.configuration != sb.configuration).then(|| (a.clone(), b.clone()))
            })
        });
        if let Some((a, b)) = configured {
            pair = Some((d, el, a, b));
            break;
        }
        if any.is_none() {
            if let Some(first) = items.first() {
                any = Some((d.clone(), el.clone(), first.clone()));
            }
        }
    }
    let export = |d: Doc, el: Element, p: Part| async move {
        let key = export_key(&d.id, &el.id, Some(&p.part_id), None);
        let target = ExportTarget {
            doc: d,
            el,
            part: Some(p),
            configuration: None,
        };
        let res = data::save(app, &target).await?;
        let bytes = std::fs::read(&res.file).map_err(|e| e.to_string())?;
        Ok::<_, String>((key, res, stl_size(&bytes)))
    };
    match (pair, any) {
        (Some((d, el, a, b)), _) => {
            let label = format!(
                "{}/{}: {} [{}] vs {} [{}]",
                d.name,
                el.name,
                a.name,
                a.source.as_ref().map_or("", |s| s.config_label.as_str()),
                b.name,
                b.source.as_ref().map_or("", |s| s.config_label.as_str())
            );
            let (key, ra, sa) = export(d.clone(), el.clone(), a).await?;
            let (_, rb, sb) = export(d, el, b).await?;
            step(
                "instance-export",
                sa.is_some() && sb.is_some() && sa != sb && ra.file != rb.file,
                format!(
                    "{label}: sizes mm {sa:?} vs {sb:?} -> {} / {}",
                    ra.file, rb.file
                ),
            );
            let check = data::check_exports(app).await?;
            step(
                "instance-change-check",
                !check.stale.contains(&key),
                format!("just-exported {key} fresh"),
            );
            let again = data::resave(app, &key).await?;
            step(
                "instance-resave",
                again.file == ra.file,
                format!("{} bytes -> {}", again.bytes, again.file),
            );
        }
        (None, Some((d, el, p))) => {
            let label = format!("{}/{}: {}", d.name, el.name, p.name);
            let (_, r, s) = export(d, el, p).await?;
            step(
                "instance-export",
                s.is_some(),
                format!(
                    "{label} (no configured pair found): size mm {s:?} -> {}",
                    r.file
                ),
            );
        }
        (None, None) => step(
            "instance-export",
            true,
            "no assembly instance available to test (skipped)".into(),
        ),
    }
    Ok(())
}

/// Bounding box size of a single binary STL, or None when `bytes` is not one
/// (for example a zip of several).
fn stl_size(bytes: &[u8]) -> Option<[f32; 3]> {
    let n = u32::from_le_bytes(bytes.get(80..84)?.try_into().ok()?) as usize;
    if n == 0 || bytes.len() != 84 + 50 * n {
        return None;
    }
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for t in 0..n {
        let tri = &bytes[84 + 50 * t..];
        for v in 0..3 {
            for (a, (lo, hi)) in lo.iter_mut().zip(hi.iter_mut()).enumerate() {
                let o = 12 + v * 12 + a * 4;
                let x = f32::from_le_bytes(tri[o..o + 4].try_into().ok()?);
                *lo = lo.min(x);
                *hi = hi.max(x);
            }
        }
    }
    Some([hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]])
}

/// "a, Brackets[b, c]": tab and folder names in sidebar order (the id of a
/// tab that is not listed).
fn describe_tree(nodes: &[TabNode], items: &[Element]) -> String {
    nodes
        .iter()
        .map(|n| match n {
            TabNode::Tab { id } => items
                .iter()
                .find(|e| &e.id == id)
                .map_or_else(|| id.clone(), |e| e.name.clone()),
            TabNode::Folder { name, children, .. } => {
                format!("{name}[{}]", describe_tree(children, items))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}
