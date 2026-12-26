//! Pictures of documents, tabs and parts from Onshape: when it is asked for one, and
//! what of its answer is kept. All of them go through `kept_or_asked`.

use crate::model::Part;
use std::future::Future;
use std::io::ErrorKind;
use std::path::Path;
use tokio::sync::Mutex;

/// The picture at `path`, else what `ask` gets from Onshape, given to `store`.
/// Nothing is asked while `used_up` says that Onshape refuses every request (402).
/// `turns`: one request after the other, as those that are out already cannot be
/// stopped by the first refusal.
pub async fn kept_or_asked<S: Future<Output = Result<(), String>>>(
    path: &Path,
    may_ask: bool,
    turns: Option<&Mutex<()>>,
    used_up: impl Fn() -> Option<&'static str>,
    ask: impl Future<Output = Result<Option<Vec<u8>>, String>>,
    store: impl FnOnce(Vec<u8>) -> S,
) -> Result<Option<Vec<u8>>, String> {
    let here = kept(path).await?;
    if here.is_some() || !may_ask {
        return Ok(here);
    }
    let _turn = match turns {
        Some(turns) => {
            let turn = turns.lock().await;
            // The one before may have been for the same picture.
            if let Some(here) = kept(path).await? {
                return Ok(Some(here));
            }
            Some(turn)
        }
        None => None,
    };
    if let Some(why) = used_up() {
        return Err(why.into());
    }
    let Some(bytes) = ask.await?.filter(|b| is_image(b)) else {
        return Ok(None);
    };
    // It can be shown all the same, and may have cost a call.
    if let Err(e) = store(bytes.clone()).await {
        eprintln!("cannot keep a picture: {e}");
    }
    Ok(Some(bytes))
}

async fn kept(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match tokio::fs::read(path).await {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// PNG, JPEG, GIF or WebP by its first bytes: a page of text with status 200 is none.
fn is_image(bytes: &[u8]) -> bool {
    [&b"\x89PNG"[..], b"\xff\xd8\xff", b"GIF8"]
        .iter()
        .any(|start| bytes.starts_with(start))
        || bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP")
}

/// An instance in an assembly can show its part in another configuration than the
/// part list of its studio. Onshape names the one of a picture
/// (`thumbnailConfigurationId`), but not in the words that an instance has for its
/// own. So an instance only has one when the studio has no configurations.
pub fn only_of_the_same_shape(items: &mut [Part]) {
    for item in items {
        if item.source.is_some() && !item.one_shape {
            item.thumb_href = None;
        }
    }
}

/// The tab and part that a picture is of: an instance shows that of its source, so
/// all instances of a part share one.
pub fn shown<'a>(tab: &'a str, part: &'a Part) -> (&'a str, &'a str) {
    match &part.source {
        Some(s) => (&s.element_id, &s.part_id),
        None => (tab, &part.part_id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::TempDir;
    use crate::source::tests::{instance, part};
    use std::cell::{Cell, RefCell};
    use tokio::sync::Barrier;

    const PNG: &[u8] = b"\x89PNG and so on";
    const USED_UP: &str = "used up (402)";

    /// A made-up Onshape that counts what it is asked for.
    #[derive(Default)]
    struct Asked {
        count: Cell<usize>,
        used_up: Cell<bool>,
        /// Holds each answer until as many requests are out.
        together: Option<Barrier>,
    }

    impl Asked {
        async fn answer(
            &self,
            what: Result<Option<&[u8]>, &str>,
        ) -> Result<Option<Vec<u8>>, String> {
            self.count.set(self.count.get() + 1);
            match &self.together {
                Some(all) => {
                    all.wait().await;
                }
                None => tokio::task::yield_now().await,
            }
            self.used_up.set(what.is_err());
            what.map(|b| b.map(<[u8]>::to_vec)).map_err(String::from)
        }

        async fn get(
            &self,
            path: &Path,
            turns: Option<&Mutex<()>>,
            what: Result<Option<&[u8]>, &str>,
        ) -> Result<Option<Vec<u8>>, String> {
            kept_or_asked(
                path,
                true,
                turns,
                || self.used_up.get().then_some(USED_UP),
                self.answer(what),
                |bytes| async move { std::fs::write(path, bytes).map_err(|e| e.to_string()) },
            )
            .await
        }
    }

    #[tokio::test]
    async fn with_keys_no_other_picture_is_asked_for_after_the_first_402() {
        let t = TempDir::new();
        let onshape = Asked::default();
        let turns = Mutex::new(());
        let paths = ["a", "b", "c"].map(|n| t.0.join(n));
        let get = |i: usize| onshape.get(&paths[i], Some(&turns), Err(USED_UP));
        let (a, b, c) = tokio::join!(get(0), get(1), get(2));
        assert_eq!([a, b, c], [(); 3].map(|()| Err(USED_UP.to_string())));
        assert_eq!(onshape.count.get(), 1);
        // What is on this computer is still shown.
        std::fs::write(&paths[1], PNG).unwrap();
        assert_eq!(get(1).await.unwrap().unwrap(), PNG);
        // And when Onshape takes requests again, it is asked again.
        onshape.used_up.set(false);
        let again = onshape.get(&paths[0], Some(&turns), Ok(Some(PNG))).await;
        assert_eq!(again.unwrap().unwrap(), PNG);
        assert_eq!(onshape.count.get(), 2);
    }

    #[tokio::test]
    async fn signed_in_no_other_picture_is_asked_for_after_a_402_either() {
        let t = TempDir::new();
        let mut onshape = Asked {
            together: Some(Barrier::new(2)),
            ..Asked::default()
        };
        let paths = ["a", "b", "c"].map(|n| t.0.join(n));
        let get = |i: usize| onshape.get(&paths[i], None, Err(USED_UP));
        // Both are out before the first answer.
        let (a, b) = tokio::join!(get(0), get(1));
        assert!(a.is_err() && b.is_err());
        assert_eq!(onshape.count.get(), 2);
        onshape.together = None;
        let get = |i: usize, what| onshape.get(&paths[i], None, what);
        assert_eq!(get(2, Ok(Some(PNG))).await, Err(USED_UP.into()));
        assert_eq!(onshape.count.get(), 2);
        onshape.used_up.set(false);
        assert_eq!(get(2, Ok(Some(PNG))).await.unwrap().unwrap(), PNG);
        assert_eq!(onshape.count.get(), 3);
    }

    #[tokio::test]
    async fn one_picture_for_two_places_is_asked_for_once() {
        let t = TempDir::new();
        let (onshape, turns, path) = (Asked::default(), Mutex::new(()), t.0.join("a"));
        let get = || onshape.get(&path, Some(&turns), Ok(Some(PNG)));
        let (a, b) = tokio::join!(get(), get());
        assert_eq!(
            (a.unwrap().unwrap(), b.unwrap().unwrap()),
            (PNG.into(), PNG.into())
        );
        assert_eq!(onshape.count.get(), 1);
    }

    #[tokio::test]
    async fn only_pictures_are_kept() {
        let t = TempDir::new();
        let onshape = Asked::default();
        let text = b"<html>Please wait</html>";
        for (name, answer) in [("a", Some(&text[..])), ("b", Some(&b""[..])), ("c", None)] {
            let path = t.0.join(name);
            assert_eq!(onshape.get(&path, None, Ok(answer)).await, Ok(None));
            assert!(!path.exists());
        }
        for image in [PNG, b"\xff\xd8\xff\xe0", b"GIF89a", b"RIFF\0\0\0\0WEBPVP8 "] {
            assert!(is_image(image));
        }
        assert!(!is_image(b"RIFF\0\0\0\0WAVE"));
    }

    #[tokio::test]
    async fn a_picture_that_cannot_be_kept_is_still_shown() {
        let t = TempDir::new();
        let path = t.0.join("no such folder").join("a");
        let onshape = Asked::default();
        let shown = onshape.get(&path, None, Ok(Some(PNG))).await;
        assert_eq!(shown.unwrap().unwrap(), PNG);
        assert_eq!(onshape.count.get(), 1);
        // One that is damaged on disk is an error, and no reason to ask.
        assert!(onshape.get(&t.0, None, Ok(Some(PNG))).await.is_err());
        assert_eq!(onshape.count.get(), 1);
    }

    #[tokio::test]
    async fn without_leave_onshape_is_not_asked() {
        let t = TempDir::new();
        let (path, asked) = (t.0.join("a"), RefCell::new(0));
        let got = kept_or_asked(
            &path,
            false,
            None,
            || None,
            async {
                *asked.borrow_mut() += 1;
                Ok(None)
            },
            |_| async { Ok(()) },
        );
        assert_eq!(got.await, Ok(None));
        assert_eq!(*asked.borrow(), 0);
    }

    #[test]
    fn an_instance_has_the_picture_of_its_part_only_when_there_is_one_shape_of_it() {
        let with = |mut p: Part, one_shape| {
            p.thumb_href = Some("https://cad.onshape.com/p".into());
            p.one_shape = one_shape;
            p
        };
        let mut items = [
            with(instance("i1", "lid <1>", "JHD", "default"), true),
            with(instance("i2", "lid <2>", "JHD", "default"), false),
            with(instance("i3", "lid <3>", "JHD", "size=2"), false),
            // In its own tab it is the one that the list was read with.
            with(part("JHD", "lid"), false),
        ];
        only_of_the_same_shape(&mut items);
        let has: Vec<_> = items.iter().map(|p| p.thumb_href.is_some()).collect();
        assert_eq!(has, [true, false, false, true]);
    }

    #[test]
    fn all_instances_of_a_part_share_its_picture() {
        let lid = part("JHD", "lid");
        let own = shown("ps", &lid);
        assert_eq!(own, ("ps", "JHD"));
        let [a, b] = ["i1", "i2"].map(|id| instance(id, "lid", "JHD", "default"));
        assert_eq!(shown("asm", &a), shown("asm", &b));
        let studio = &a.source.as_ref().unwrap().element_id;
        assert_eq!(shown("asm", &a), (studio.as_str(), "JHD"));
    }
}
