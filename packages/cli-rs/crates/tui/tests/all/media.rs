//! Rich media: the media model against TypeScript's over generated inputs, the strip's fit, the seek bar's columns,
//! the seek throttle, the poster cap under random scrolling, and the wiring from a tile to the viewer.

use crate::support::model::{self, Failure, Model, Rng};
use crate::support::{self, Fake, Harness, user};

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use opencode_api::generated::{LocationRef, SessionMessageInfo};
use opencode_local::cli_config::Info;
use opencode_tui::features::startup::Args;
use opencode_tui::media::model::{self as media, MediaItem, MediaKind};
use opencode_tui::media::seek::{Throttle, head, time_at};
use opencode_tui::media::tile::strip_tiles;
use opencode_tui::{Deps, Route};
use opencode_util::temp::TempDir;
use opentui::prelude::*;
use opentui::testing::TestApp;
use serde_json::{Value, json};

const ID: &str = "ses_media";

fn fixture(name: &str) -> String {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tui/test/fixture/media").join(name);
    base64::engine::general_purpose::STANDARD.encode(std::fs::read(file).unwrap())
}

/// Runs `RM-media.ts` over `cases` of `kind`.
fn typescript(kind: &str, cases: &[Value]) -> Option<Vec<Value>> {
    let root = support::ts_root()?;
    let value = support::solid_oracle("RM-media.ts", &root, &[], &json!({ "kind": kind, "cases": cases }));
    Some(value.as_array().unwrap().clone())
}

const MIMES: &[&str] = &[
    "image/png",
    "IMAGE/JPEG",
    "video/mp4",
    "Video/QuickTime",
    "video/x-m4v",
    "video/webm",
    "application/octet-stream",
    "",
    "text/plain",
    "application/pdf",
];
const NAMES: &[&str] = &[
    "a.png",
    "clip.MOV",
    "dir/b.m4v",
    "C:\\clips\\c.mp4",
    "dir\\d.mp4",
    ".mp4",
    "x.tar.gz",
    "photo.JPEG",
    "movie.webm",
    "notes",
    "",
];
const URIS: &[&str] = &[
    "file:///tmp/a%20b.mp4",
    "file:///tmp/a b.mp4",
    "file:///c:/clips/x.png",
    "file:///C:/clips/x.png",
    "file://server/share/y.mov",
    "file://localhost/tmp/z.mp4",
    "file:///tmp/bad%ZZ.mp4",
    "file:///tmp/%E2%9C%93.png",
    "data:video/mp4;base64,AAAA",
    "data:image/png;base64,iVBO",
    "media:0000000000000000000000000000000000000000000000000000000000000000",
    "https://example.com/a.mp4",
];

fn kind(rng: &mut Rng) -> MediaKind {
    *rng.pick(&[MediaKind::Image, MediaKind::Video, MediaKind::Other])
}

fn kind_name(kind: MediaKind) -> &'static str {
    kind.label()
}

/// A generated item, as Rust holds it and as TypeScript reads it.
fn item(rng: &mut Rng, id: usize) -> (MediaItem, Value) {
    let pick = |rng: &mut Rng, pool: &[&str]| (rng.below(4) > 0).then(|| (*rng.pick(pool)).to_owned());
    let item = MediaItem {
        id: format!("i{id}"),
        kind: kind(rng),
        mime: (*rng.pick(MIMES)).to_owned(),
        uri: (*rng.pick(URIS)).into(),
        name: pick(rng, NAMES),
        path: (rng.below(4) == 0).then(|| (*rng.pick(&["/home/me/v.mp4", "C:\\v\\w.MOV", "/tmp/x.png"])).to_owned()),
        source: (rng.below(3) == 0).then(|| (*rng.pick(URIS)).to_owned()),
        location: None,
    };
    let value = json!({
        "id": item.id, "kind": kind_name(item.kind), "mime": item.mime, "uri": &*item.uri,
        "name": item.name, "path": item.path, "source": item.source,
    });
    let value = Value::Object(value.as_object().unwrap().clone().into_iter().filter(|(_, v)| !v.is_null()).collect());
    (item, value)
}

/// The model agrees with TypeScript's on kinds, playability, names, paths and the viewer's list of each file once.
#[test]
fn the_media_model_matches_typescript() {
    let mut rng = Rng::new(7);
    let pairs: Vec<(String, Option<String>)> = MIMES
        .iter()
        .flat_map(|mime| {
            NAMES.iter().map(move |name| ((*mime).to_owned(), (!name.is_empty()).then(|| (*name).to_owned())))
        })
        .collect();
    let cases: Vec<Value> = pairs.iter().map(|(mime, name)| json!({ "mime": mime, "name": name })).collect();
    let Some(expected) = typescript("kind", &cases) else { return };
    for ((mime, name), expected) in pairs.iter().zip(expected) {
        assert_eq!(kind_name(media::media_kind(mime, name.as_deref())), expected, "{mime} {name:?}");
    }
    let items: Vec<(MediaItem, Value)> = (0..400).map(|id| item(&mut rng, id)).collect();
    let values: Vec<Value> = items.iter().map(|(_, value)| value.clone()).collect();
    for (kind, check) in [
        ("playable", &(|item: &MediaItem| json!(media::is_playable_video(item))) as &dyn Fn(&MediaItem) -> Value),
        ("name", &|item: &MediaItem| json!(media::media_name(item))),
        ("path", &|item: &MediaItem| json!(media::media_path(item))),
        ("key", &|item: &MediaItem| json!(media::media_file_key(item))),
    ] {
        let expected = typescript(kind, &values).unwrap();
        for ((item, value), expected) in items.iter().zip(expected) {
            assert_eq!(check(item), expected, "{kind} of {value}");
        }
    }
    let galleries: Vec<(Vec<usize>, Option<usize>)> = (0..200)
        .map(|_| {
            let picked: Vec<usize> = (0..rng.below(8)).map(|_| rng.below(items.len())).collect();
            let at = (!picked.is_empty() && rng.below(3) > 0).then(|| picked[rng.below(picked.len())]);
            (picked, at)
        })
        .collect();
    let cases: Vec<Value> = galleries
        .iter()
        .map(|(picked, at)| {
            json!({ "items": picked.iter().map(|index| &items[*index].1).collect::<Vec<_>>(), "item": at.map(|index| &items[index].1) })
        })
        .collect();
    let expected = typescript("viewer", &cases).unwrap();
    for ((picked, at), expected) in galleries.iter().zip(expected) {
        let gallery: Vec<MediaItem> = picked.iter().map(|index| items[*index].0.clone()).collect();
        let (unique, index) = media::viewer_media(&gallery, at.map(|index| &items[index].0));
        let ids: Vec<&str> = unique.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(json!(ids), expected["ids"], "{picked:?} at {at:?}");
        // An empty gallery has no index; the viewer never opens over one.
        if !ids.is_empty() {
            assert_eq!(json!(index), expected["index"], "{picked:?} at {at:?}");
        }
    }
}

/// A session's media, collected message by message, is TypeScript's for user files, tool files and generated images.
#[test]
fn collected_media_matches_typescript() {
    let mut rng = Rng::new(11);
    let file = |rng: &mut Rng| {
        let mime = *rng.pick(MIMES);
        let mut value = json!({ "data": "QUJD", "mime": mime, "source": { "type": "inline" } });
        if rng.below(2) == 0 {
            value["name"] = json!(rng.pick(NAMES));
        }
        if rng.below(3) == 0 {
            value["mention"] = json!({ "text": "@a", "start": 0, "end": 2 });
        }
        if rng.below(4) == 0 {
            value["source"] = json!({ "type": "uri", "uri": rng.pick(URIS) });
        }
        value
    };
    let content = |rng: &mut Rng| {
        let mime = *rng.pick(MIMES);
        let uri = match rng.below(4) {
            0 => format!("data:{mime};base64,QUJD"),
            1 => format!("data:{mime};base64,"),
            2 => "media:".to_owned() + &"ab".repeat(32),
            _ => (*rng.pick(URIS)).to_owned(),
        };
        json!({ "type": "file", "uri": uri, "mime": mime, "name": rng.pick(NAMES) })
    };
    let messages: Vec<Value> = (0..300)
        .map(|index| match rng.below(3) {
            0 => {
                let mut value = user(&format!("msg_{index}"), 1000, "x");
                value["files"] = Value::Array((0..rng.below(4)).map(|_| file(&mut rng)).collect());
                value
            }
            1 => json!({
                "id": format!("msg_{index}"), "type": "assistant", "agent": "build", "model": { "id": "m", "providerID": "p" },
                "time": { "created": 2000, "completed": 3000 }, "finish": "stop",
                "tokens": { "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } }, "cost": 0,
                "content": (0..rng.below(3)).map(|part| json!({
                    "type": "tool", "id": format!("call_{part}"), "name": "screenshot", "time": { "created": 2000, "ran": 2000 },
                    "state": { "status": "completed", "input": {}, "content": (0..rng.below(3)).map(|_| content(&mut rng)).collect::<Vec<_>>() },
                })).collect::<Vec<_>>(),
            }),
            _ => {
                let file = rng.pick(&["/work/out/a.png", "C:\\work\\b.webp", "/tmp/c", "relative/d.png", "/elsewhere/e.gif"]);
                json!({
                    "id": format!("msg_{index}"), "type": "synthetic", "time": { "created": 4000 },
                    "text": format!("Generated. Saved image: {file} (12 KB). Done"),
                    "metadata": { "source": "experimental_image_generate", "state": *rng.pick(&["completed", "failed"]) },
                })
            }
        })
        .collect();
    let location = json!({ "directory": "/work" });
    let cases: Vec<Value> = messages
        .iter()
        .enumerate()
        .map(|(index, message)| json!({ "messages": [message], "location": location, "local": index % 2 == 0 }))
        .collect();
    let Some(expected) = typescript("collect", &cases) else { return };
    let location: LocationRef = serde_json::from_value(location).unwrap();
    for (index, (message, expected)) in messages.iter().zip(expected).enumerate() {
        let info: SessionMessageInfo = serde_json::from_value(message.clone()).unwrap();
        let actual: Vec<Value> = media::message_media(&info, Some(&location), index % 2 == 0)
            .iter()
            .map(|item| {
                json!({ "id": item.id, "kind": kind_name(item.kind), "mime": item.mime, "uri": &*item.uri, "name": item.name, "source": item.source })
            })
            .collect();
        assert_eq!(Value::Array(actual), expected, "{message}");
    }
}

const TOKENS: &[&str] = &[
    "see",
    "out.mp4",
    "./clips/a.MOV",
    "/abs/b.m4v",
    "~/c.mp4",
    "C:\\v\\d.mp4",
    "file:///tmp/e%20f.mp4",
    "file://host/g.mp4",
    "file:///README.md#.mp4",
    "FILE:///C:/x/y.mp4",
    "https://x.com/h.mp4",
    "*.mp4",
    "a?.mp4",
    "demo(1).mp4",
    "(i.mp4)",
    "**j.mp4**",
    "k.mp4.",
    "--output=l.mp4",
    "\\\\server\\share\\m.mp4",
    "media:n.mp4",
    "n.webm",
    "it's",
    "o.mp4,",
    "’p.mp4",
    "é.mp4",
    "q.mov。",
    "r.mp4…",
    "bad%ZZ.mp4",
    "s t.mp4",
    "-i",
    "x\\y.mp4",
    "//proto/rel.mp4",
    "a=b=c.mp4",
];

/// A generated line of a reply: tokens, some in backticks, quotes or links.
fn reply_line(rng: &mut Rng) -> String {
    let words: Vec<String> = (0..1 + rng.below(7))
        .map(|_| {
            let token = *rng.pick(TOKENS);
            match rng.below(9) {
                0 => format!("`{token} {}`", rng.pick(TOKENS)),
                1 => format!("\"{token}\""),
                2 => format!("'{token}'"),
                3 => format!("[label]({token})"),
                4 => format!("[label](<{token} {}>)", rng.pick(TOKENS)),
                5 => format!("[l]({token} \"title\")"),
                6 => format!("x\"{token}"),
                _ => token.to_owned(),
            }
        })
        .collect();
    words.join(*rng.pick(&[" ", "  ", "\t", ", "]))
}

/// The videos a reply names are exactly TypeScript's, in its order, for POSIX, Windows and UNC sessions.
#[test]
fn reply_mentions_match_typescript() {
    let mut rng = Rng::new(13);
    let cases: Vec<(String, &str, Option<&str>)> = (0..600)
        .map(|_| {
            let text = (0..1 + rng.below(3)).map(|_| reply_line(&mut rng)).collect::<Vec<_>>().join("\n");
            let directory = *rng.pick(&["/work", "C:\\work", "\\\\wsl.localhost\\Ubuntu\\home"]);
            (text, directory, (rng.below(2) == 0).then_some("/home/me"))
        })
        .collect();
    let values: Vec<Value> = cases
        .iter()
        .map(|(text, directory, home)| json!({ "text": text, "directory": directory, "home": home }))
        .collect();
    let Some(expected) = typescript("mentions", &values) else { return };
    // The generator must reach the parser's branches: most replies name some video, and many name several.
    let named = expected.iter().filter(|videos| videos.as_array().unwrap().len() > 1).count();
    assert!(named > cases.len() / 3, "only {named} generated replies name several videos");
    for ((text, directory, home), expected) in cases.iter().zip(expected) {
        let actual: Vec<Value> = media::mentioned_videos(text, directory, *home)
            .into_iter()
            .map(|(file, mime)| json!([file, mime]))
            .collect();
        assert_eq!(Value::Array(actual), expected, "{text:?} in {directory}");
    }
}

/// A finished reply shows the existing videos its text parts name, each file once, numbered as TypeScript numbers
/// them; a reply still running shows none.
#[test]
fn reply_media_matches_typescript() {
    let mut rng = Rng::new(17);
    let location = json!({ "directory": "/work" });
    let existing =
        ["/work/out.mp4", "/abs/b.m4v", "/work/clips/a.MOV", "/home/me/c.mp4", "/work/demo(1).mp4", "/work/s t.mp4"];
    let cases: Vec<Value> = (0..300)
        .map(|index| {
            let parts: Vec<Value> = (0..1 + rng.below(3))
                .map(|_| json!({ "type": "text", "id": "p", "text": reply_line(&mut rng) }))
                .collect();
            let mut time = json!({ "created": 2000 });
            if rng.below(4) > 0 {
                time["completed"] = json!(3000);
            }
            let message = json!({
                "id": format!("msg_{index}"), "type": "assistant", "agent": "build", "model": { "id": "m", "providerID": "p" },
                "time": time, "content": parts,
                "tokens": { "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } }, "cost": 0,
            });
            json!({ "messages": [message], "location": location, "home": "/home/me", "existing": existing })
        })
        .collect();
    let Some(expected) = typescript("replies", &cases) else { return };
    let shown = expected.iter().filter(|items| !items.as_array().unwrap().is_empty()).count();
    assert!(shown > cases.len() / 4, "only {shown} generated replies show a video");
    let location: LocationRef = serde_json::from_value(location).unwrap();
    let exists = |file: &str, _: &LocationRef| existing.contains(&file);
    let mentioned = media::Mentioned { home: Some("/home/me"), exists: &exists };
    for (case, expected) in cases.iter().zip(expected) {
        let SessionMessageInfo::Assistant(message) = serde_json::from_value(case["messages"][0].clone()).unwrap()
        else {
            unreachable!()
        };
        let actual: Vec<Value> = media::reply_media(&message, &location, &mentioned)
            .iter()
            .map(|item| json!({ "id": item.id, "mime": item.mime, "uri": &*item.uri, "name": item.name }))
            .collect();
        assert_eq!(Value::Array(actual), expected, "{}", case["messages"][0]);
    }
}

/// A reply's Markdown shows local images: relative, absolute, `file://`, `~/` and Windows paths, with titles, spaces and
/// parens, but none in code, escaped, on the network or of another type.
#[test]
fn a_replys_markdown_names_its_local_images() {
    let posix: &[(&str, &[&str])] = &[
        ("![Preview](./screenshot.png)", &["/work/screenshot.png"]),
        ("a ![x](a.png)![y](/abs/b.JPG) ![z](a.png)", &["/work/a.png", "/abs/b.JPG"]),
        ("![x](file:///abs/s%20t.png) ![y](~/c.webp)", &["/abs/s t.png", "/home/me/c.webp"]),
        (
            "![x](<my shot.png>) ![y](my%20cat.png \"Cat\") ![z](z.png 'Z')",
            &["/work/my shot.png", "/work/my cat.png", "/work/z.png"],
        ),
        ("| ![x](demo(1).png) |", &["/work/demo(1).png"]),
        ("`![x](a.png)` ``![x](`b.png)`` \\![x](c.png) [x](d.png)", &[]),
        ("```md\n![x](a.png)\n```\n![x](b.png)\n~~~\n![x](c.png)", &["/work/b.png"]),
        ("a ` b ![x](a.png)", &["/work/a.png"]),
        ("![x](https://example.com/a.png) ![x](data:image/png;base64,AA) ![x](//host/a.png) ![x](a.txt) ![x]()", &[]),
    ];
    for (text, expected) in posix {
        let files: Vec<String> =
            media::markdown_images(text, "/work", Some("/home/me")).into_iter().map(|(file, _)| file).collect();
        assert_eq!(files, *expected, "{text:?}");
    }
    let windows = media::markdown_images("![x](out\\a.png) ![y](D:/b.png)", "C:\\work", None);
    assert_eq!(windows, [("C:\\work\\out\\a.png".to_owned(), "image/png"), ("D:\\b.png".to_owned(), "image/png")]);
}

/// Durations and poster times are TypeScript's, from zero to past an hour.
#[test]
fn durations_and_posters_match_typescript() {
    let seconds: Vec<f64> = (0..400).map(|step| f64::from(step) * 9.7 + f64::from(step % 7) * 0.31).collect();
    let cases: Vec<Value> = seconds.iter().map(|seconds| json!(seconds)).collect();
    let Some(expected) = typescript("duration", &cases) else { return };
    for (seconds, expected) in seconds.iter().zip(expected) {
        assert_eq!(json!(opencode_tui::media::tile::format_duration(*seconds)), expected[0], "{seconds}");
        // serde_json reads floats to within an ulp.
        let poster = opencode_tui::media::tile::poster_time(*seconds);
        assert!((poster - expected[1].as_f64().unwrap()).abs() < 1e-9, "{seconds}: {poster} {}", expected[1]);
    }
}

/// Pruning a media directory keeps the same files as TypeScript's, whatever the files' ages and sizes.
#[test]
fn pruning_matches_typescript() {
    if support::ts_root().is_none() {
        return;
    }
    let mut rng = Rng::new(5);
    for _ in 0..20 {
        let (rust, ts) = (opencode_util::temp::tempdir().unwrap(), opencode_util::temp::tempdir().unwrap());
        let now = std::time::SystemTime::now();
        // Ages well away from the one- and seven-day limits, so the two runs' clocks do not matter.
        let ages = [
            Duration::from_secs(60),
            Duration::from_secs(3 * 3600),
            Duration::from_secs(2 * 86400),
            Duration::from_secs(9 * 86400),
        ];
        for index in 0..rng.below(12) {
            let name = if rng.below(5) == 0 { format!("f{index}.mp4.x.tmp") } else { format!("f{index}.mp4") };
            let (size, age) = (rng.below(40), *rng.pick(&ages) + Duration::from_secs(index as u64));
            for dir in [&rust, &ts] {
                let file = dir.path().join(&name);
                std::fs::write(&file, vec![0; size]).unwrap();
                std::fs::File::options().write(true).open(&file).unwrap().set_modified(now - age).unwrap();
            }
        }
        let bytes = rng.below(120) as u64;
        let limits = opencode_tui::media::files::Limits { bytes, ..opencode_tui::media::files::LIMITS };
        opencode_tui::media::files::prune(rust.path(), limits, now);
        typescript("prune", &[json!({ "directory": ts.path(), "bytes": bytes })]).unwrap();
        assert_eq!(listing(&rust), listing(&ts), "budget {bytes}");
    }
}

fn listing(dir: &TempDir) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

/// A strip shows TypeScript's tiles at TypeScript's widths: all of them when they fit, else as many as fit beside
/// "+N more", and at least one.
#[test]
fn strip_tiles_match_typescript() {
    let mut rng = Rng::new(3);
    // Items as Rust and TypeScript hold them, a width and a height.
    type Case = (Vec<(MediaItem, Value)>, u16, u16);
    let cases: Vec<Case> = (0..2000)
        .map(|_| {
            let items = (0..1 + rng.below(9))
                .map(|id| {
                    let (mut item, mut value) = item(&mut rng, id);
                    item.kind = if rng.below(2) == 0 { MediaKind::Video } else { MediaKind::Image };
                    value["kind"] = json!(kind_name(item.kind));
                    (item, value)
                })
                .collect();
            (items, rng.below(160) as u16, 4 + rng.below(5) as u16)
        })
        .collect();
    let values: Vec<Value> = cases
        .iter()
        .map(|(items, width, height)| {
            json!({ "items": items.iter().map(|(_, value)| value).collect::<Vec<_>>(), "width": width, "height": height })
        })
        .collect();
    let Some(expected) = typescript("strip", &values) else { return };
    for ((items, width, height), expected) in cases.iter().zip(expected) {
        let items: Vec<MediaItem> = items.iter().map(|(item, _)| item.clone()).collect();
        assert_eq!(json!(strip_tiles(&items, *width, *height)), expected, "{width}x{height}");
    }
}

/// Zoom and pan land where TypeScript's `zoom.ts` lands, step after step, over generated sources, stages and steps:
/// the same view, crop and cells, with steps that multiply back to 1 landing on the fit.
#[test]
fn zoom_matches_typescript() {
    use opencode_tui::media::zoom::{self, Geometry, Point, Size, View};
    let mut rng = Rng::new(43);
    let uniform =
        |rng: &mut Rng, low: f64, high: f64| low + (high - low) * (rng.below(1 << 20) as f64 / f64::from(1 << 20));
    let cases: Vec<(Geometry, View, f64, Vec<Value>)> = (0..400)
        .map(|_| {
            let source = Size { width: 1.0 + rng.below(3000) as f64, height: 1.0 + rng.below(2000) as f64 };
            let stage = Size { width: 1.0 + rng.below(200) as f64, height: 1.0 + rng.below(60) as f64 };
            let cell_aspect = *rng.pick(&[2.0, 2.1, 1.85, 2.5]);
            let view = View {
                zoom: uniform(&mut rng, 0.5, 40.0),
                x: uniform(&mut rng, -100.0, source.width + 100.0),
                y: uniform(&mut rng, -100.0, source.height + 100.0),
            };
            let steps = (0..1 + rng.below(8))
                .map(|_| match rng.below(3) {
                    0 => json!({ "dx": rng.below(101) as f64 - 50.0, "dy": rng.below(41) as f64 - 20.0 }),
                    _ => {
                        let factor = *rng.pick(&[1.5, 1.0 / 1.5, 1.25, 0.8, 2.0, 0.5]);
                        let point = (rng.below(3) > 0).then(|| {
                            json!({ "x": rng.below(stage.width as usize) as f64, "y": rng.below(stage.height as usize) as f64 })
                        });
                        json!({ "factor": factor, "point": point })
                    }
                })
                .collect();
            (Geometry { source, stage, cell_aspect }, view, *rng.pick(&[2.0, 8.0, 9.6, 10.0, 12.5]), steps)
        })
        .collect();
    let values: Vec<Value> = cases
        .iter()
        .map(|(geometry, view, pixels, steps)| {
            json!({
                "geometry": {
                    "source": { "width": geometry.source.width, "height": geometry.source.height },
                    "stage": { "width": geometry.stage.width, "height": geometry.stage.height },
                    "cellAspect": geometry.cell_aspect,
                },
                "view": { "zoom": view.zoom, "x": view.x, "y": view.y },
                "cellPixels": pixels,
                "steps": steps,
            })
        })
        .collect();
    let Some(expected) = typescript("zoom", &values) else { return };
    // Floats compare within rounding of their JSON text; crops and cells are whole numbers and compare exactly.
    let close =
        |actual: f64, expected: &Value| (actual - expected.as_f64().unwrap()).abs() <= 1e-9 * actual.abs().max(1.0);
    for ((geometry, view, pixels, steps), expected) in cases.iter().zip(expected) {
        assert!(close(zoom::fill_zoom(*geometry), &expected["fill"]), "fill of {geometry:?}");
        assert!(close(zoom::actual_zoom(*geometry, *pixels), &expected["actual"]), "actual of {geometry:?}");
        let mut current = *view;
        for (step, expected) in steps.iter().zip(expected["layouts"].as_array().unwrap()) {
            current = match step["factor"].as_f64() {
                Some(factor) => {
                    let point = step["point"]
                        .as_object()
                        .map(|point| Point { x: point["x"].as_f64().unwrap(), y: point["y"].as_f64().unwrap() });
                    zoom::zoom_at(*geometry, current, factor, point)
                }
                None => zoom::pan_by(*geometry, current, step["dx"].as_f64().unwrap(), step["dy"].as_f64().unwrap()),
            };
            let layout = zoom::layout_view(*geometry, current);
            let context = format!("{geometry:?} from {view:?} after {step}");
            for (actual, key) in [(layout.view.zoom, "zoom"), (layout.view.x, "x"), (layout.view.y, "y")] {
                assert!(
                    close(actual, &expected["view"][key]),
                    "view {key} {actual} != {} for {context}",
                    expected["view"][key]
                );
            }
            assert!(close(layout.scale, &expected["scale"]), "scale for {context}");
            for (region, name) in [(layout.crop, "crop"), (layout.rect, "rect")] {
                let actual = [region.left, region.top, region.width, region.height];
                let expected = ["left", "top", "width", "height"].map(|key| expected[name][key].as_f64().unwrap());
                assert_eq!(actual, expected, "{name} for {context}");
            }
        }
    }
}

/// Images draw with the protocol TypeScript picks for every environment: a forced one, Kitty or Sixel as the terminal
/// supports them, blocks in tmux, and Sixel only with a known pixel size.
#[test]
fn image_protocols_match_typescript() {
    use opencode_tui::media::resolve_protocol;
    use opentui::native::ImageProtocol;
    let protocols = [ImageProtocol::Auto, ImageProtocol::Kitty, ImageProtocol::Sixel, ImageProtocol::Blocks];
    let name = |protocol: ImageProtocol| match protocol {
        ImageProtocol::Auto => "auto",
        ImageProtocol::Kitty => "kitty",
        ImageProtocol::Sixel => "sixel",
        _ => "blocks",
    };
    let cases: Vec<(ImageProtocol, [bool; 4])> = protocols
        .iter()
        .flat_map(|protocol| (0..16).map(move |bits| (*protocol, [0, 1, 2, 3].map(|bit| bits & (1 << bit) != 0))))
        .collect();
    let values: Vec<Value> = cases
        .iter()
        .map(|(protocol, [tmux, kitty, sixel, resolution])| {
            json!({ "configured": name(*protocol), "tmux": tmux, "kitty": kitty, "sixel": sixel, "resolution": resolution })
        })
        .collect();
    let Some(expected) = typescript("protocol", &values) else { return };
    for ((protocol, [tmux, kitty, sixel, resolution]), expected) in cases.iter().zip(expected) {
        let actual = resolve_protocol(*protocol, *tmux, *kitty, *sixel, *resolution);
        assert_eq!(json!(name(actual)), expected, "{:?}", values[0]);
    }
}

/// A tile's poster state follows where the tile is, whatever moves it: here only the height of a box above it, which
/// scrolls nothing and resizes no tile. Each tile is near the screen exactly when it is within half a screen of it.
#[test]
fn posters_follow_a_tile_moved_without_a_scroll_or_resize() {
    use opencode_tui::media::tile::Strip;
    let app = TestApp::new(60, 20);
    let tui =
        support::mount_empty(&app, support::component_info(json!({ "experimental": { "rich_media": true } })), None);
    let spacer = View::new(app.app()).height(0).shrink(0.0);
    let strip = Strip::new(&tui);
    let video = MediaItem {
        id: "v".into(),
        kind: MediaKind::Video,
        mime: "video/mp4".into(),
        uri: format!("data:video/mp4;base64,{}", fixture("video-only.mp4")).into(),
        name: Some("v.mp4".into()),
        path: None,
        source: None,
        location: None,
    };
    let height = 4;
    strip.update(&[video], 60, height, std::rc::Rc::new(|_, _| {}));
    let column = View::new(app.app())
        .absolute()
        .position(Edge::Left, 0)
        .position(Edge::Top, 0)
        .width(Length::percent(100.0))
        .z_index(5000)
        .column()
        .child(&spacer)
        .child(strip.root());
    app.app().root().add(&column);
    let mut rng = Rng::new(47);
    for _ in 0..40 {
        let top = rng.below(60) as i32;
        spacer.height(top as u16);
        // The frame lays the box out and finds the tile moved; the next places it.
        app.render();
        app.render();
        let near = top < 20 + 10 && top + i32::from(height) > -10;
        assert_eq!(tui.media.posters_shown(), usize::from(near), "a tile at row {top}");
    }
}

/// With rich media on, Kitty images go through files; turning it off brings back the transport asked for before.
#[test]
fn rich_media_asks_for_the_kitty_file_transport() {
    use opentui::native::KittyImageTransport;
    let app = TestApp::new(60, 20);
    let tui = support::mount_empty(&app, support::component_info(json!({})), None);
    let before = tui.app.kitty_image_transport_status().requested;
    let mut rng = Rng::new(53);
    for _ in 0..12 {
        let on = rng.below(2) == 0;
        // Without a config file, a settings write applies at once.
        opencode_tui::dialogs::settings::update(&tui, move |draft| {
            opencode_tui::dialogs::settings::set_path(draft, &["experimental", "rich_media"], json!(on));
        });
        let requested = tui.app.kitty_image_transport_status().requested;
        assert_eq!(requested, if on { KittyImageTransport::File } else { before }, "rich media {on}");
    }
}

/// A click on any column seeks to a time whose playhead is that column, the ends are the start and the end, and
/// later columns are later times.
#[test]
fn every_seek_bar_column_lands_under_the_pointer() {
    for width in 2..=200u16 {
        for duration in [0.5, 3.0, 61.25, 3600.0] {
            let times: Vec<f64> = (0..width).map(|column| time_at(column, width, duration)).collect();
            assert_eq!(times[0], 0.0);
            assert_eq!(times[usize::from(width) - 1], duration);
            assert!(times.windows(2).all(|pair| pair[0] < pair[1]), "{width} {duration}");
            for (column, time) in (0..width).zip(&times) {
                assert_eq!(head(*time, width, duration), column, "{width} {duration}");
            }
        }
    }
}

/// The seek throttle never runs the same time twice in a row, runs pushes at least 120 ms apart, and always lands
/// the last time pushed.
#[test]
fn the_seek_throttle_keeps_its_contract() {
    let mut rng = Rng::new(9);
    for _ in 0..50 {
        let app = TestApp::new(10, 2);
        let runs: std::rc::Rc<std::cell::RefCell<Vec<(std::time::Instant, f64)>>> = Default::default();
        let (log, clock) = (runs.clone(), app.app().clone());
        let throttle = Throttle::new(app.app(), Duration::ZERO, move |time| log.borrow_mut().push((clock.now(), time)));
        let mut last = None;
        for _ in 0..40 {
            let time = f64::from(rng.below(6) as u32);
            match rng.below(4) {
                0 => {
                    throttle.flush(time);
                    last = Some(time);
                }
                _ => {
                    throttle.push(time);
                    last = Some(time);
                }
            }
            app.advance(Duration::from_millis(rng.below(150) as u64));
        }
        app.advance(Duration::from_secs(1));
        let runs = runs.borrow();
        assert!(runs.windows(2).all(|pair| pair[0].1 != pair[1].1), "a repeat: {runs:?}");
        assert_eq!(runs.last().map(|run| run.1).or(last), last, "the last push did not land");
    }
}

/// A scroll, a resize, the viewer, or time passing.
#[derive(Clone, Debug)]
enum Step {
    Scroll(bool),
    Resize(u16),
    Viewer(bool),
    Wait(u64),
    /// Rests the pointer on a tile on screen, which plays it.
    Hover,
}

struct Posters;

impl Model for Posters {
    type Command = Step;

    fn generate(&self, rng: &mut Rng, steps: usize) -> Vec<Step> {
        (0..steps)
            .map(|_| match rng.below(6) {
                0 => Step::Resize(20 + rng.below(40) as u16),
                1 => Step::Viewer(rng.below(2) == 0),
                2 => Step::Wait(rng.below(3000) as u64),
                3 => Step::Hover,
                _ => Step::Scroll(rng.below(2) == 0),
            })
            .collect()
    }

    fn run(&self, steps: &[Step]) -> Option<Failure> {
        let video = base64::engine::general_purpose::STANDARD.decode(fixture("video-only.mp4")).unwrap();
        // Bytes after the end make each its own file, with a still of its own.
        let clip =
            |index: usize| base64::engine::general_purpose::STANDARD.encode([&video[..], &vec![0; index]].concat());
        let tools = (0..8).map(|index| {
            tool(&format!("call_{index}"), vec![file(&format!("v{index}.mp4"), "video/mp4", &clip(index))])
        });
        let (h, _home) = open(100, 30, user("msg_1", 1000, "Record"), tools.collect(), rich());
        h.wait_for("screenshot");
        let fail = |site, step, detail: String| Some(Failure { property: "stills", site, step, detail });
        for (index, step) in steps.iter().enumerate() {
            match step {
                Step::Scroll(down) => h.app.scroll(50, 10, *down),
                Step::Resize(rows) => h.app.resize(100, *rows),
                Step::Viewer(true) => {
                    opencode_tui::media::viewer::open(&h.tui, vec![media_item()], 0, Default::default())
                }
                Step::Viewer(false) => opencode_tui::media::viewer::close(&h.tui),
                Step::Wait(ms) => h.app.advance(Duration::from_millis(*ms)),
                Step::Hover => {
                    let (x, y) = support::at(&h.app.text(), "▶").unwrap_or((99, 29));
                    h.app.hover(x + 3, y.saturating_sub(1));
                    h.app.advance(Duration::from_millis(400));
                    // A tile that became active plays once its file is found.
                    let media = &h.tui.media;
                    h.wait("the tile did not play", || media.active().is_none() || media.tile_decoders() > 0);
                }
            }
            h.app.render();
            // One reads a still, and one more may play.
            let open = h.tui.media.tile_decoders();
            if open > 2 {
                return fail("cap", index, format!("{open} decoders"));
            }
        }
        // Once nothing plays, every tile near the screen gets its still, one at a time, and then no decoder is left.
        opencode_tui::media::viewer::close(&h.tui);
        h.app.hover(99, 29);
        let media = &h.tui.media;
        let settled = || (media.tile_decoders(), media.stills_shown(), media.posters_shown());
        let done = h.app.wait_until(support::WAIT, || {
            h.app.advance(Duration::from_millis(50));
            h.app.render();
            let (open, shown, near) = settled();
            open == 0 && shown == near
        });
        let (open, shown, near) = settled();
        (!done).then(|| Failure {
            property: "stills",
            site: "settled",
            step: steps.len(),
            detail: format!("{open} decoders, {shown} stills for {near} tiles"),
        })
    }
}

pub(crate) fn media_item() -> MediaItem {
    MediaItem {
        id: "x".into(),
        kind: MediaKind::Image,
        mime: "image/png".into(),
        uri: format!("data:image/png;base64,{}", fixture("image.png")).into(),
        name: Some("x.png".into()),
        path: None,
        source: None,
        location: None,
    }
}

/// Whatever the scrolling, resizing and viewer, the inline tiles open at most two decoders at once, and once nothing
/// plays and nothing new is near the screen, none; every tile near the screen then shows its still.
#[test]
fn tile_decoders_stay_bounded_whatever_the_scroll_and_the_viewer() {
    model::check(&Posters, 4, 12);
}

/// A click on a tile opens the viewer over the session's media, at the clicked item, each file once.
#[test]
fn a_tile_opens_the_viewer_over_the_session_media() {
    let png = fixture("image.png");
    let mut prompt = user("msg_1", 1000, "Look at this");
    prompt["files"] =
        json!([{ "data": png, "mime": "image/png", "name": "photo.png", "source": { "type": "inline" } }]);
    let dot = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";
    // The same picture again is one file, so the gallery has three.
    let shots = tool(
        "call_1",
        vec![
            file("clip.mp4", "video/mp4", &fixture("video-only.mp4")),
            file("shot.png", "image/png", dot),
            file("again.png", "image/png", &png),
        ],
    );
    let (h, _home) = open(100, 40, prompt, vec![shots], rich());
    h.wait_for("▶ 0:0");
    let (x, y) = h.find("▶ 0:0");
    h.app.click(x, y);
    let screen = h.wait_for("2 of 3");
    assert!(screen.contains("clip.mp4"), "{screen}");
    // Keys that would leave the session or change its panes do nothing behind the viewer, and shift and an arrow seek
    // the video.
    let (sidebar, mode) = (h.tui.frame.sidebar_shown(), h.tui.keymap.mode());
    ["n", "t", "b", "down", "up"].into_iter().for_each(|key| h.leader(key));
    h.app.press("shift+right");
    h.app.render();
    assert!(matches!(&*h.tui.route(), Route::Session { .. }) && h.app.text().contains("2 of 3"), "{}", h.app.text());
    assert_eq!((h.tui.frame.sidebar_shown(), h.tui.keymap.mode()), (sidebar, mode));
    // An arrow moves off the video and keeps the cards; a narrower terminal replaces them with narrower ones, and
    // frees them.
    let marker = std::rc::Rc::new(());
    support::mark_at(&h.app, "▶", 2, &marker);
    h.app.press("right");
    h.wait_for("3 of 3");
    assert!(std::rc::Rc::strong_count(&marker) > 1, "the card was built again");
    h.app.resize(40, 40);
    h.wait("the old cards stayed", || std::rc::Rc::strong_count(&marker) == 1);
    h.app.press("escape");
    h.wait("Escape closes the viewer", || !h.tui.media.viewer_open());
}

/// A finished reply's text shows the server videos it names, once a listing finds them, and `<leader>i` opens the
/// viewer over the session's media at its last item, or over the draft's attachments once it has some.
#[test]
fn a_reply_shows_the_videos_it_names_and_the_viewer_lists_them() {
    let reply = json!({
        "id": "msg_2", "type": "assistant", "agent": "build", "model": { "id": "m", "providerID": "p" },
        "time": { "created": 2000, "completed": 3000 }, "finish": "stop",
        "tokens": { "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } }, "cost": 0,
        "content": [{ "type": "text", "id": "t", "text": "Rendered `out/clip.mp4` and out/missing.mp4." }],
    });
    let messages = [user("msg_1", 1000, "Render it"), reply];
    let fake = Fake::new(move |seen| {
        let path = format!("/api/session/{ID}");
        match (seen.method.as_str(), seen.path.as_str()) {
            ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
            ("GET", p) if p == path => (200, json!({ "data": support::session(ID, "Media") })),
            ("GET", p) if p == format!("{path}/message") => {
                (200, json!({ "data": messages.iter().rev().cloned().collect::<Vec<_>>(), "cursor": {} }))
            }
            ("GET", "/api/fs/list") => (
                200,
                json!({ "location": { "directory": "/work" }, "data": [{ "path": "out/clip.mp4", "type": "file" }] }),
            ),
            _ => support::base(seen, "/work"),
        }
    });
    let home = opencode_util::temp::tempdir().unwrap();
    let deps = Deps {
        config: support::config(Info { animations: Some(false), ..rich() }),
        route: Route::Session { id: opencode_api::generated::SessionID(ID.into()) },
        roots: support::roots(support::paths(home.path()), "test"),
        ..support::deps(Arc::new(fake))
    };
    let h = support::mount(100, 30, deps);
    let screen = h.wait_for("video · clip.mp4");
    assert!(!screen.contains("missing.mp4 ") && screen.contains("Rendered"), "{screen}");
    h.leader("i");
    let screen = h.wait_for("1 of 1");
    assert!(screen.contains("clip.mp4"), "{screen}");
    h.app.press("escape");
    h.app.paste(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tui/test/fixture/media/image.png"));
    h.wait("no attachment", || h.text().contains("[Image 1]"));
    h.leader("i");
    let screen = h.wait_for("1 of 1");
    assert!(screen.contains("image.png"), "{screen}");
}

/// A finished image generation shows its picture under its notice, and a click on it opens the viewer; without rich
/// media, or once it failed, the notice stands alone.
#[test]
fn a_generated_image_shows_under_its_notice() {
    let dir = opencode_util::temp::tempdir().unwrap();
    let path = dir.path().join("sunburst.png");
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tui/test/fixture/media/image.png"), &path).unwrap();
    let show = |state: &str, info: Info| {
        let notice = json!({
            "id": "msg_2", "type": "synthetic", "time": { "created": 2000 }, "description": "Image generation",
            "text": format!("Saved image: {} (1 KB).", path.display()),
            "metadata": { "source": "generate_image", "jobID": "job_1", "state": state },
        });
        let messages = json!([notice, user("msg_1", 1000, "Draw a sunburst")]);
        // The image lies outside the session's directory, which only a local server's files may.
        let args = Args { local: true, ..Args::default() };
        let (h, home, _) = mount_as(100, 30, info, args, move |seen| {
            seen.path.ends_with("/message").then(|| json!({ "data": messages, "cursor": {} }))
        });
        h.wait_for("Image generation");
        (h, home)
    };
    // Quiet too keeps the notice, for its picture.
    let quiet = support::decode(r#"{ "experimental": { "rich_media": true }, "session": { "verbosity": "low" } }"#);
    for info in [rich(), quiet] {
        let (h, _home) = show("completed", info);
        let (x, y) = h.find("Image generation");
        h.wait("no picture under the notice", || {
            h.app.click(x, y + 3);
            h.app.render();
            h.tui.media.viewer_open()
        });
        let screen = h.wait_for("1 of 1");
        assert!(screen.contains("sunburst.png"), "{screen}");
    }
    let plain =
        || support::decode(r#"{ "experimental": { "rich_media": false }, "session": { "verbosity": "high" } }"#);
    for (state, info) in [("error", rich()), ("completed", plain())] {
        let (h, _home) = show(state, info);
        let (x, y) = h.find("Image generation");
        h.app.click(x, y + 3);
        h.app.render();
        assert!(!h.tui.media.viewer_open(), "{state}: {}", h.app.text());
    }
}

/// A finished reply shows the image its Markdown names, at every verbosity, and a click opens the viewer on it.
#[test]
fn a_reply_shows_the_images_in_its_markdown() {
    let dir = opencode_util::temp::tempdir().unwrap();
    let path = dir.path().join("screenshot.png");
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tui/test/fixture/media/image.png"), &path).unwrap();
    for verbosity in ["low", "high"] {
        let reply = json!({
            "id": "msg_2", "type": "assistant", "agent": "build", "model": { "id": "m", "providerID": "p" },
            "time": { "created": 2000, "completed": 3000 }, "finish": "stop",
            "tokens": { "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } }, "cost": 0,
            "content": [{ "type": "text", "id": "t",
                "text": format!("Rendered.\n\n![Preview](<{}>)\n\n![Gone](./missing.png)", path.display()) }],
        });
        let messages = json!([reply, user("msg_1", 1000, "Render it")]);
        let info: Info = support::decode(&format!(
            r#"{{ "animations": false, "experimental": {{ "rich_media": true }}, "session": {{ "verbosity": "{verbosity}" }} }}"#
        ));
        let args = Args { local: true, ..Args::default() };
        let (h, _home, _) = mount_as(100, 40, info, args, move |seen| {
            seen.path.ends_with("/message").then(|| json!({ "data": messages, "cursor": {} }))
        });
        h.wait_for("Rendered.");
        let (x, y) = h.find("Rendered.");
        // The picture has no text to find: it is the first thing below the reply that opens the viewer.
        h.wait("no picture under the reply", || {
            (y + 2..y + 9).any(|row| {
                h.app.click(x + 2, row);
                h.app.render();
                h.tui.media.viewer_open()
            })
        });
        let screen = h.wait_for("1 of 1");
        assert!(screen.contains("screenshot.png"), "{verbosity}: {screen}");
    }
}

/// The PiP is a third of the width within 24 to 48 cells and at least two video rows, and wherever it is dragged, it
/// stays on a screen it fits on.
#[test]
fn the_pip_stays_on_screen_wherever_it_is_dragged() {
    use opencode_tui::media::pip::{place, size};
    let mut rng = Rng::new(19);
    for _ in 0..20_000 {
        let screen = (1 + rng.below(240) as u16, 1 + rng.below(90) as u16);
        let aspect = *rng.pick(&[16.0 / 9.0, 4.0 / 3.0, 1.0, 9.0 / 16.0, 21.0 / 9.0]);
        let (width, rows) = size(screen, aspect, *rng.pick(&[2.0, 2.2, 1.8]));
        assert!(width <= screen.0.max(1) && (width >= screen.0.min(24)) && width <= 48, "{width} in {screen:?}");
        assert!(rows >= 2 && rows <= (screen.1 / 2).max(2), "{rows} in {screen:?}");
        let moved = (rng.below(3) > 0).then(|| (rng.below(600) as i32 - 300, rng.below(200) as i32 - 100));
        let (left, top) = place(screen, (width, rows), moved);
        if width <= screen.0 {
            assert!(left + width <= screen.0, "{left}+{width} past {screen:?}");
        }
        if rows + 2 <= screen.1 {
            assert!(top + rows + 2 <= screen.1, "{top}+{rows} past {screen:?}");
        }
        if let Some((x, y)) = moved {
            let inside = |value: i32, low: i32, high: i32| low <= value && value <= high;
            if inside(x, 0, i32::from(screen.0) - i32::from(width)) {
                assert_eq!(i32::from(left), x, "a drag inside the screen moves it there");
            }
            if inside(y, 0, i32::from(screen.1) - i32::from(rows) - 2) {
                assert_eq!(i32::from(top), y, "a drag inside the screen moves it there");
            }
        }
    }
}

/// A press on a PiP control is its click: dragging from it moves no window.
#[test]
fn a_press_on_a_pip_control_drags_nothing() {
    let video = file("clip.mp4", "video/mp4", &fixture("video-only.mp4"));
    let (h, _home) = open(100, 40, user("msg_1", 1000, "Clip"), vec![tool("call_1", vec![video])], rich());
    h.wait_for("▶ 0:0");
    let item = opencode_tui::media::gallery(&h.tui, &opencode_api::generated::SessionID(ID.into()));
    let playback = opencode_tui::media::viewer::Playback { playing: Some(false), ..Default::default() };
    opencode_tui::media::pip::open(&h.tui, item[0].clone(), playback);
    for control in ["⤢", "✕"] {
        let (grip, _) = h.find("⠿");
        let (x, y) = h.find(control);
        h.app.drag((x, y), (x.saturating_sub(30), y.saturating_sub(10)));
        h.app.render();
        assert_eq!(h.find("⠿").0, grip, "a press on {control} dragged the PiP");
    }
}

/// A video moved from the viewer to the PiP and back keeps its sound and loop settings, and the viewer and the PiP
/// are never both open.
#[test]
fn a_video_keeps_its_settings_through_the_pip() {
    let (h, _home) = open(
        100,
        40,
        user("msg_1", 1000, "Clip"),
        vec![tool("call_1", vec![file("clip.mp4", "video/mp4", &fixture("video-only.mp4"))])],
        rich(),
    );
    h.wait_for("▶ 0:0");
    let mut rng = Rng::new(23);
    for _ in 0..4 {
        h.dispatch("session.media.view");
        // The viewer hands only a loaded video to the PiP; its transport row shows once the video has loaded.
        h.wait_for("↻");
        let (muted, looping) = (rng.below(2) == 0, rng.below(2) == 0);
        if muted {
            h.app.press("m");
        }
        if looping {
            h.app.press("l");
        }
        h.app.press("p");
        assert!(h.app.wait_until(support::WAIT, || h.tui.media.pip_open() && !h.tui.media.viewer_open()));
        h.wait_for("⠿ clip.mp4");
        h.dispatch("media.pip.expand");
        assert!(h.app.wait_until(support::WAIT, || h.tui.media.viewer_open() && !h.tui.media.pip_open()));
        h.wait_for("1 of 1");
        let settings = h.tui.media.viewer_settings().unwrap();
        assert_eq!(settings, (muted, looping), "after the PiP");
        h.app.press("escape");
        assert!(h.app.wait_until(support::WAIT, || !h.tui.media.viewer_open()));
    }
}

/// Replaces `dir` in every string of `value` with `<state>`, so two runs in their own directories compare.
fn normalized(value: &Value, dir: &std::path::Path) -> Value {
    let raw = dir.to_string_lossy();
    let url = url::Url::from_file_path(dir).unwrap();
    let prefix = url.as_str().trim_end_matches('/');
    // Node/Bun's `pathToFileURL` percent-encodes `~` (e.g. `RUNNER~1` on Windows); `Url::from_file_path` leaves it.
    let encoded = prefix.replace('~', "%7E");
    fn rewrite(value: &Value, raw: &str, prefix: &str, encoded: &str) -> Value {
        match value {
            Value::String(text) => Value::String(
                text.replace(prefix, "file://<state>").replace(encoded, "file://<state>").replace(raw, "<state>"),
            ),
            Value::Array(items) => Value::Array(items.iter().map(|item| rewrite(item, raw, prefix, encoded)).collect()),
            Value::Object(map) => {
                Value::Object(map.iter().map(|(k, v)| (k.clone(), rewrite(v, raw, prefix, encoded))).collect())
            }
            other => other.clone(),
        }
    }
    rewrite(value, &raw, prefix, &encoded)
}

/// History and the stash keep a prompt's videos as files under the state directory, named for their content, and a
/// server's file with its origin, as TypeScript does.
#[test]
fn kept_prompts_match_typescript() {
    if support::ts_root().is_none() {
        return;
    }
    let mut rng = Rng::new(29);
    let videos = ["AAAA", "AAEC", "ZGF0YQ=="];
    for _ in 0..40 {
        let files: Vec<Value> = (0..1 + rng.below(4))
            .map(|_| match rng.below(6) {
                0 => {
                    let mut file = json!({ "uri": "file:///srv/a.mp4", "mime": "video/mp4" });
                    match rng.below(3) {
                        0 => file["server"] = json!("http://old:1"),
                        1 => file["server"] = Value::Null,
                        _ => {}
                    }
                    file
                }
                1 => json!({ "uri": "file:///srv/b.mp4", "mime": "video/mp4", "mention": { "text": "@b" } }),
                2 => {
                    let mime = *rng.pick(&["video/mp4", "video/quicktime", "video/x-odd+1", "VIDEO/MP4"]);
                    let mut file = json!({ "uri": format!("data:{mime};base64,{}", rng.pick(&videos)), "mime": mime });
                    match rng.below(3) {
                        0 => file["path"] = json!("/home/me/clip.mp4"),
                        1 => file["path"] = json!(""),
                        _ => {}
                    }
                    file
                }
                3 => json!({ "uri": "data:image/png;base64,iVBO", "mime": "image/png" }),
                4 => {
                    json!({ "uri": "file:///home/me/kept.mov", "path": "/home/me/kept.mov", "mime": "video/quicktime" })
                }
                _ => json!({ "uri": "data:video/mp4,notbase64", "mime": "video/mp4" }),
            })
            .collect();
        let prompt = json!({ "text": "x", "pasted": [], "files": files });
        let (rust, ts) = (opencode_util::temp::tempdir().unwrap(), opencode_util::temp::tempdir().unwrap());
        let server = "http://127.0.0.1:4096";
        let actual = opencode_tui::prompt::media::persistable(&prompt, rust.path(), server);
        let expected =
            &typescript("persist", &[json!({ "prompt": prompt, "state": ts.path(), "server": server })]).unwrap()[0];
        assert_eq!(normalized(&actual, rust.path()), normalized(&expected["prompt"], ts.path()), "{prompt}");
        let names = |dir: &TempDir| -> Value {
            let mut names: Vec<String> = std::fs::read_dir(dir.path().join("prompt-media"))
                .map(|entries| entries.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect())
                .unwrap_or_default();
            names.sort();
            json!(names)
        };
        assert_eq!(names(&rust), expected["files"], "{prompt}");
    }
}

/// Pruning kept videos leaves exactly what TypeScript's leaves: the ones history or the stash names, and the young.
#[test]
fn prompt_media_pruning_matches_typescript() {
    if support::ts_root().is_none() {
        return;
    }
    let mut rng = Rng::new(31);
    for _ in 0..20 {
        let (rust, ts) = (opencode_util::temp::tempdir().unwrap(), opencode_util::temp::tempdir().unwrap());
        let now = std::time::SystemTime::now();
        let names: Vec<String> = (0..rng.below(6)).map(|index| format!("{index:064}.mp4")).collect();
        let named: Vec<&String> = names.iter().filter(|_| rng.below(2) == 0).collect();
        let history = named.iter().map(|name| format!("{{\"text\":\"{name}\",\"pasted\":[]}}\n")).collect::<String>();
        let stash_file = rng.below(3);
        for dir in [&rust, &ts] {
            let media = dir.path().join("prompt-media");
            std::fs::create_dir_all(&media).unwrap();
            for (index, name) in names.iter().enumerate() {
                let file = media.join(name);
                std::fs::write(&file, b"v").unwrap();
                let age = if index % 2 == 0 { Duration::from_secs(2 * 86400) } else { Duration::from_secs(3600) };
                std::fs::File::options().write(true).open(&file).unwrap().set_modified(now - age).unwrap();
            }
            std::fs::write(dir.path().join("prompt-history.jsonl"), &history).unwrap();
            match stash_file {
                0 => std::fs::write(dir.path().join("prompt-stash.jsonl"), "").unwrap(),
                1 => std::fs::create_dir(dir.path().join("prompt-stash.jsonl")).unwrap(),
                _ => {}
            }
        }
        opencode_tui::prompt::media::prune_prompt_media(rust.path(), now);
        let expected = typescript("prompts", &[json!({ "state": ts.path() })]).unwrap();
        let mut left: Vec<String> = std::fs::read_dir(rust.path().join("prompt-media"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(json!(left), expected[0], "names {names:?}, history names {named:?}, stash {stash_file}");
    }
}

/// A submit leaves out exactly the files TypeScript reads again from a local path, or drops as another server's.
#[test]
fn kept_attachments_match_typescript() {
    let mut rng = Rng::new(37);
    let server = "http://127.0.0.1:4096";
    let files: Vec<Value> = (0..300)
        .map(|_| {
            let mut file = json!({ "uri": rng.pick(&["file:///a.mp4", "data:video/mp4;base64,AA", "file:///b.png"]) });
            match rng.below(3) {
                0 => file["path"] = json!("/p/a.mp4"),
                1 => file["path"] = json!(""),
                _ => {}
            }
            match rng.below(4) {
                0 => file["server"] = json!(server),
                1 => file["server"] = json!("http://other:1"),
                2 => file["server"] = json!(""),
                _ => {}
            }
            file
        })
        .collect();
    // Without rich media there is no server to compare with, and a recalled server file goes as it is.
    for (local, server) in [(true, Some(server)), (false, Some(server)), (true, None), (false, None)] {
        let case = json!({ "files": files, "local": local, "server": server });
        let Some(expected) = typescript("keep", &[case]) else { return };
        for (file, kept) in files.iter().zip(expected[0].as_array().unwrap()) {
            let (_, dropped) = opencode_tui::prompt::media::sendable(&json!({ "files": [file] }), local, server);
            assert_eq!(json!(!dropped.is_empty()), *kept, "{file} local {local} server {server:?}");
        }
    }
}

/// A paste attaches what TypeScript's attaches, and stays text where TypeScript's does, naming the same video as the
/// one over the shared attachment limit. The files probe that limit: a video near it, two videos near half of it, and a
/// video beside a few bytes.
#[test]
fn pastes_match_typescript() {
    use opencode_tui_ui::prompt_input::attach::{self, MAX_LOCAL_ATTACHMENT_BYTES as LIMIT, Resolved};
    if support::ts_root().is_none() {
        return;
    }
    let dir = opencode_util::temp::tempdir().unwrap();
    let files = [
        ("near.mp4", LIMIT - 1),
        ("at.mov", LIMIT),
        ("over.m4v", LIMIT + 1),
        ("half.mp4", LIMIT / 2),
        ("half.MOV", LIMIT / 2 + 1),
        ("less.m4v", LIMIT / 2 - 1),
        ("few.mp4", 2),
        ("few.png", 2),
        ("few.svg", 3),
        ("few.pdf", 3),
        ("big.png", LIMIT + 1),
        ("notes.txt", 10),
    ];
    for (name, size) in files {
        std::fs::File::create(dir.path().join(name)).unwrap().set_len(size).unwrap();
    }
    let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    let names: Vec<&str> = files.iter().map(|(name, _)| *name).chain(["missing.mp4"]).collect();
    let mut rng = Rng::new(41);
    let pastes: Vec<(String, bool)> = (0..60)
        .map(|_| {
            let text = (0..1 + rng.below(3))
                .map(|_| {
                    let file = path(rng.pick(&names));
                    match rng.below(3) {
                        0 => format!("'{file}'"),
                        1 => format!("file://{file}"),
                        _ => file,
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            (text, rng.below(3) > 0)
        })
        .collect();
    let cases: Vec<Value> = pastes.iter().map(|(text, video)| json!({ "text": text, "video": video })).collect();
    let attached = typescript("paste", &cases).unwrap();
    let oversized = typescript("oversized", &cases).unwrap();
    let mut seen = [0; 3];
    for (((text, video), attached), oversized) in pastes.iter().zip(attached).zip(oversized) {
        let actual = attach::resolve(text, cfg!(windows), *video).map(|items| {
            let items = items.iter().map(|item| match item {
                Resolved::Text { filename, .. } => {
                    json!({ "type": "text", "filename": filename, "path": null, "video": false, "bytes": null })
                }
                Resolved::File { uri, filename, path } => {
                    let bytes = attach::data_uri(uri).unwrap().len() as u64;
                    let video = uri.starts_with("data:video/");
                    // A pasted video is read at once, all of it (RM-prompt-video), where TypeScript keeps its path.
                    if video {
                        assert_eq!(bytes, std::fs::metadata(path).unwrap().len(), "{text}");
                    }
                    let bytes = (!video).then_some(bytes);
                    json!({ "type": "file", "filename": filename, "path": path, "video": video, "bytes": bytes })
                }
            });
            items.collect::<Vec<_>>()
        });
        assert_eq!(json!(actual), attached, "{text} with video {video}");
        let named = attach::oversized_video(text, cfg!(windows));
        assert_eq!(json!(named), oversized, "{text}");
        seen[if named.is_some() {
            2
        } else if actual.is_some() {
            1
        } else {
            0
        }] += 1;
    }
    // The pastes reach every outcome: text, attached, and text naming a video over the limit.
    assert!(seen.iter().all(|count| *count > 0), "{seen:?}");
}

fn file(name: &str, mime: &str, data: &str) -> Value {
    json!({ "type": "file", "uri": format!("data:{mime};base64,{data}"), "mime": mime, "name": name })
}

fn tool(id: &str, content: Vec<Value>) -> Value {
    json!({
        "type": "tool", "id": id, "name": "screenshot", "time": { "created": 2000, "ran": 2000, "completed": 2100 },
        "state": { "status": "completed", "input": {}, "content": content },
    })
}

/// A session whose second message is an assistant reply with `tools`, under `info`.
fn open(width: u16, height: u16, first: Value, tools: Vec<Value>, info: Info) -> (Harness, TempDir) {
    let reply = json!({
        "id": "msg_2", "type": "assistant", "agent": "build", "model": { "id": "m", "providerID": "p" },
        "time": { "created": 2000, "completed": 3000 }, "content": tools, "finish": "stop",
        "tokens": { "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } }, "cost": 0,
    });
    let messages = json!([reply, first]);
    let (h, home, _) = mount(width, height, info, move |seen| {
        seen.path.ends_with("/message").then(|| json!({ "data": messages, "cursor": {} }))
    });
    (h, home)
}

/// The session `ID`, under `info`, whose messages `read` answers, and the requests it got.
fn mount(
    width: u16,
    height: u16,
    info: Info,
    read: impl Fn(&support::Seen) -> Option<Value> + Send + Sync + 'static,
) -> (Harness, TempDir, support::Log) {
    mount_as(width, height, info, Args::default(), read)
}

fn mount_as(
    width: u16,
    height: u16,
    info: Info,
    args: Args,
    read: impl Fn(&support::Seen) -> Option<Value> + Send + Sync + 'static,
) -> (Harness, TempDir, support::Log) {
    let fake = Fake::new(move |seen| match seen.path.as_str() {
        "/api/session" => (200, json!({ "data": [], "cursor": {} })),
        path if path == format!("/api/session/{ID}") => (200, json!({ "data": support::session(ID, "Media") })),
        path if path.starts_with(&format!("/api/session/{ID}/")) => {
            read(seen).map_or_else(|| support::base(seen, "/work"), |data| (200, data))
        }
        _ => support::base(seen, "/work"),
    });
    let (home, log) = (opencode_util::temp::tempdir().unwrap(), fake.log());
    let deps = Deps {
        config: support::config(Info { animations: Some(false), ..info }),
        route: Route::Session { id: opencode_api::generated::SessionID(ID.into()) },
        roots: support::roots(support::paths(home.path()), "test"),
        ..support::deps(Arc::new(fake))
    };
    (support::mount_on(TestApp::new(width, height), deps, args), home, log)
}

fn rich() -> Info {
    support::decode(r#"{ "experimental": { "rich_media": true }, "session": { "verbosity": "high" } }"#)
}

/// `<leader>i` with no media loaded opens on the newest page with some and adds older pages around the current item,
/// whose picture still shows when it lands after they moved it. An unloaded image holds a hash rather than its bytes,
/// and its message is read once.
#[test]
fn the_viewer_adds_unloaded_pages_without_their_bytes() {
    let picture = |id: &str, name: &str, data: &str| {
        let mut prompt = user(id, 1000, name);
        prompt["files"] = json!([{ "data": data, "mime": "image/png", "name": name, "source": { "type": "inline" } }]);
        prompt
    };
    let old = picture("msg_1", "old.png", &fixture("image.png"));
    let new = picture(
        "msg_2",
        "new.png",
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==",
    );
    // The newest image's message is read only once the older page has moved it.
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(gate);
    let (h, _home, log) = mount(100, 40, rich(), move |seen| match (seen.path.rsplit('/').next(), &seen.query) {
        (Some("message"), query) if query.contains("cursor=c2") => Some(json!({ "data": [old], "cursor": {} })),
        (Some("message"), query) if query.contains("cursor=c1") => {
            Some(json!({ "data": [new], "cursor": { "next": "c2" } }))
        }
        (Some("message"), _) => Some(json!({ "data": [user("msg_3", 1000, "Hi")], "cursor": { "next": "c1" } })),
        (Some("msg_1"), _) => Some(json!({ "data": old })),
        (Some("msg_2"), _) => gate.lock().unwrap().recv().ok().map(|()| json!({ "data": new })),
        _ => None,
    });
    h.wait_for("Hi");
    h.dispatch("session.media.view");
    h.wait_for("2 of 2");
    release.send(()).unwrap();
    h.app.press("i");
    h.wait_for("1×1");
    let gallery = opencode_tui::media::gallery(&h.tui, &opencode_api::generated::SessionID(ID.into()));
    assert!(gallery.iter().all(|item| item.uri.starts_with("lazy:ses_media:")), "{gallery:?}");
    h.app.press("left");
    h.wait_for("1 of 2");
    let reads = |id: &str| log.lock().unwrap().iter().filter(|seen| seen.path.ends_with(id)).count();
    assert!(h.app.wait_until(support::WAIT, || reads("/msg_1") == 1 && reads("/msg_2") == 1));
}

/// `<leader>i` stays on while pages no scan has read may hold media, and goes off once one finds none, as for a whole
/// session without.
#[test]
fn media_view_waits_for_unloaded_pages() {
    for more in [false, true] {
        let (h, _home, _) = mount(100, 40, rich(), move |seen| {
            let (older, next) = (seen.query.contains("cursor="), more.then_some("older"));
            let data = if older { json!([]) } else { json!([user("msg_1", 1000, "Hi")]) };
            seen.path
                .ends_with("/message")
                .then(|| json!({ "data": data, "cursor": { "next": next.filter(|_| !older) } }))
        });
        h.wait_for("Hi");
        let has_media = || opencode_tui::media::has_media(&h.tui, &opencode_api::generated::SessionID(ID.into()));
        assert_eq!(has_media(), more);
        if more {
            h.dispatch("session.media.view");
            h.wait_for("No media in this session");
            assert!(!has_media());
        }
    }
}
fn mount_assets(
    reply: impl Fn(&support::Seen) -> Option<support::Reply> + Send + Sync + 'static,
) -> (Harness, TempDir, support::Log) {
    let fake = Fake::new(move |seen| {
        reply(seen).unwrap_or_else(|| match seen.path.as_str() {
            "/api/session" => (200, json!({ "data": [], "cursor": {} })),
            path if path == format!("/api/session/{ID}") => (200, json!({ "data": support::session(ID, "Media") })),
            _ => support::base(seen, "/work"),
        })
    });
    let (home, log) = (opencode_util::temp::tempdir().unwrap(), fake.log());
    let deps = Deps {
        config: support::config(Info { animations: Some(false), ..rich() }),
        route: Route::Session { id: opencode_api::generated::SessionID(ID.into()) },
        roots: support::roots(support::paths(home.path()), "test"),
        ..support::deps(Arc::new(fake))
    };
    (support::mount(100, 40, deps), home, log)
}

fn asset_row(id: &str, key: &str, blob_id: &str) -> Value {
    json!({
        "id": id, "sessionID": ID, "messageID": id.split(':').next().unwrap(), "source": "reply",
        "type": "image", "mime": "image/png", "name": format!("{blob_id}.png"), "key": key,
        "blobID": blob_id, "time": { "created": 1, "updated": 1 },
    })
}

fn enqueue_image(h: &Harness, inbox_id: &str, delivery: &str, seq: i64, data: &str) {
    let event: opencode_api::generated::V2Event = serde_json::from_value(json!({
        "id": format!("evt_{inbox_id}"), "created": seq, "type": "session.inbox.enqueued",
        "durable": { "aggregateID": ID, "seq": seq, "version": 1 },
        "data": {
            "sessionID": ID, "inboxID": inbox_id,
            "item": {
                "type": "user", "delivery": delivery,
                "payload": {
                    "text": inbox_id,
                    "files": [{ "mime": "image/png", "data": data, "name": format!("{inbox_id}.png"), "source": { "type": "inline" } }]
                }
            }
        }
    }))
    .unwrap();
    h.tui.data.apply([event]);
}

#[test]
fn viewer_uses_session_asset_and_merges_pending_steered() {
    let rows = vec![
        asset_row("m1:0", "file:local:/work/a.png", "blob_1"),
        asset_row("m2:0", "file:local:/work/b.png", "blob_2"),
    ];
    let (h, _home, log) = mount_assets(move |seen| match seen.path.as_str() {
        p if p.ends_with("/asset") => Some((200, json!({ "data": rows, "cursor": {} }))),
        p if p.ends_with("/message") => {
            Some((200, json!({ "data": [user("m3", 1000, "Hi")], "cursor": { "next": "c1" } })))
        }
        _ => None,
    });
    h.wait_for("Hi");
    enqueue_image(&h, "msg_steer", "steer", 2, &fixture("image.png"));
    enqueue_image(
        &h,
        "msg_queue",
        "queue",
        3,
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==",
    );
    h.dispatch("session.media.view");
    h.wait_for("3 of 3");
    assert!(!log.lock().unwrap().iter().any(|seen| seen.path.ends_with("/message") && seen.query.contains("cursor=")));
}

#[test]
fn viewer_clamps_and_closes_when_indexed_assets_are_removed() {
    let list = Arc::new(std::sync::Mutex::new(vec![
        asset_row("m1:0", "file:local:/work/a.png", "blob_1"),
        asset_row("m2:0", "file:local:/work/b.png", "blob_2"),
    ]));
    let current = list.clone();
    let (h, _home, _) = mount_assets(move |seen| match seen.path.as_str() {
        p if p.ends_with("/asset") => Some((200, json!({ "data": *current.lock().unwrap(), "cursor": {} }))),
        p if p.ends_with("/message") => Some((200, json!({ "data": [user("m3", 1000, "Hi")], "cursor": {} }))),
        _ => None,
    });
    h.wait_for("Hi");
    opencode_tui::media::open_gallery(&h.tui, &opencode_api::generated::SessionID(ID.into()), None);
    h.wait_for("2 of 2");
    list.lock().unwrap().pop();
    let remove = |id: &str, asset_id: &str| {
        serde_json::from_value::<opencode_api::generated::V2Event>(json!({
            "id": id, "created": 10, "type": "session.asset.removed",
            "data": { "sessionID": ID, "assetID": asset_id },
        }))
        .unwrap()
    };
    h.tui.data.apply([remove("e1", "m2:0")]);
    h.wait_for("1 of 1");
    list.lock().unwrap().clear();
    h.tui.data.apply([remove("e2", "m1:0")]);
    assert!(h.app.wait_until(support::WAIT, || !h.tui.media.viewer_open()));
}

#[test]
fn viewer_empty_asset_index_and_503_fallback() {
    // Empty index clears has_media without paging older messages.
    let (h, _home, log) = mount_assets(|seen| match seen.path.as_str() {
        p if p.ends_with("/asset") => Some((200, json!({ "data": [], "cursor": {} }))),
        p if p.ends_with("/message") => {
            Some((200, json!({ "data": [user("m1", 1000, "Hi")], "cursor": { "next": "c1" } })))
        }
        _ => None,
    });
    h.wait_for("Hi");
    let sid = opencode_api::generated::SessionID(ID.into());
    assert!(opencode_tui::media::has_media(&h.tui, &sid));
    h.dispatch("session.media.view");
    h.wait_for("No media in this session");
    assert!(!opencode_tui::media::has_media(&h.tui, &sid));
    assert!(!log.lock().unwrap().iter().any(|seen| seen.path.ends_with("/message") && seen.query.contains("cursor=")));

    // 503 ServiceUnavailableError falls back to the legacy page walker.
    let mut old = user("m0", 900, "old");
    old["files"] = json!([{ "data": fixture("image.png"), "mime": "image/png", "name": "old.png", "source": { "type": "inline" } }]);
    let (h, _home, _) = mount_assets(move |seen| match seen.path.as_str() {
        p if p.ends_with("/asset") => {
            Some((503, json!({ "_tag": "ServiceUnavailableError", "service": "session_asset", "message": "off" })))
        }
        p if p.ends_with("/message") && seen.query.contains("cursor=c1") => {
            Some((200, json!({ "data": [old], "cursor": {} })))
        }
        p if p.ends_with("/message") => {
            Some((200, json!({ "data": [user("m1", 1000, "Hi")], "cursor": { "next": "c1" } })))
        }
        _ => None,
    });
    h.wait_for("Hi");
    h.dispatch("session.media.view");
    h.wait_for("1 of 1");
}
