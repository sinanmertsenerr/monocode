use super::tests::{completed, showcase};
use super::*;
use monocode_core::visual::Shape;
use serde_json::json;

fn replace(path: &str, old: &str, new: &str) -> ToolCall {
    completed(
        "Edit",
        json!({"file_path": path, "old_string": old, "new_string": new}),
    )
}

fn single(call: &ToolCall) -> ShowcaseItem {
    let (mut items, compare) = showcase("Değişti.", &[call]);
    assert!(!compare);
    assert_eq!(items.len(), 1);
    items.pop().unwrap()
}

#[test]
fn the_count_comes_from_the_edit_and_highlights_only_the_difference() {
    let call = replace(
        "src/teslimat.ts",
        "const kapasite = 3;",
        "const kapasite = 5;",
    );
    let answer = "Kapasite 100 oldu.";
    let tree = explain(answer, &[&call]).unwrap();
    tree.validate().unwrap();
    assert!(!covers_answer(answer, &tree));
    let Node::Showcase {
        items,
        compare: false,
        ..
    } = tree
    else {
        panic!()
    };
    let [item] = items.as_slice() else { panic!() };
    assert!(item.title.contains("kapasite"));
    assert!(item.summary.contains("teslimat.ts"));
    assert!(matches!(
        &item.details, Some(Node::Code { source, language, .. })
        if source == "-const kapasite = 3;\n+const kapasite = 5;" && language == "diff"
    ));
    let Node::Canvas { shapes, .. } = &item.view else {
        panic!("expected count marks")
    };
    let circles = shapes
        .iter()
        .filter_map(|s| match s {
            Shape::Circle { y, color, .. } => Some((*y, *color)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(circles.len(), 8);
    assert_eq!(
        circles.iter().filter(|(y, _)| *y == circles[0].0).count(),
        3
    );
    assert_eq!(
        circles
            .iter()
            .filter(|(_, c)| *c == ThemeColor::Accent)
            .count(),
        2
    );
    assert!(shapes.iter().any(
        |s| matches!(s, Shape::Label { text, color: ThemeColor::Accent, .. } if text == "+2")
    ));
    assert!(item.title.contains("3 → 5") && item.summary.contains("+2"));
}

#[test]
fn a_single_recorded_hunk_keeps_the_exact_lines_but_never_copies_context() {
    let mut call = completed("fileChange", json!({"paths":["src/config.ts"]}));
    call.output = "src/config.ts\n--- a/src/config.ts\n+++ b/src/config.ts\n@@ -8,3 +8,3 @@\n const password = 'hidden';\n-    const max = 5;\n+    const max = 2;\n next();".into();
    let item = single(&call);
    assert!(!format!("{item:?}").contains("hidden"));
    assert!(matches!(&item.details, Some(Node::Code { source, .. })
        if source == "-    const max = 5;\n+    const max = 2;"));
    let Node::Canvas { shapes, .. } = &item.view else {
        panic!()
    };
    assert!(
        shapes
            .iter()
            .any(|s| matches!(s, Shape::Label { text, .. } if text == "−3"))
    );
}

#[test]
fn a_boolean_and_a_css_size_show_the_literal_values_only() {
    for (path, old, new, before, after) in [
        (
            "src/ui.ts",
            "const visible = false;",
            "const visible = true;",
            "false",
            "true",
        ),
        ("ui.css", "  gap: 12px;", "  gap: 20px;", "12px", "20px"),
    ] {
        let item = single(&replace(path, old, new));
        assert!(matches!(item.details, Some(Node::Code { .. })));
        let Node::Grid { children, .. } = &item.view else {
            panic!()
        };
        assert!(matches!(&children[0], Node::Stat { value, .. } if value == before));
        assert!(matches!(&children[1], Node::Stat { value, .. } if value == after));
        if path.ends_with(".css") {
            assert!(matches!(&children[2], Node::Stat { value, .. } if value == "+8px"));
        } else {
            assert_eq!(children.len(), 2);
        }
    }
}

#[test]
fn expressions_renames_mixed_units_and_non_code_stay_as_diffs() {
    for (path, old, new) in [
        ("a.ts", "const a = 3;", "const b = 5;"),
        ("a.ts", "const a = 3;", "const a = true;"),
        ("a.ts", "const a = 3;", "const a = 3 + 2;"),
        ("a.ts", "const a = 3;", "const a = 5; run();"),
        ("a.ts", "const a = 3;", "const a = 05;"),
        ("a.ts", "const a = 3;", "const a = 5.2;"),
        ("a.ts", "const a = 3;", "const a = 99999999999999999999;"),
        ("a.ts", "const a = '3';", "const a = '5';"),
        ("a.ts", "// const a = 3;", "// const a = 5;"),
        (
            "a.ts",
            "const a = 3;\nlet x = 1;",
            "const a = 5;\nlet x = 2;",
        ),
        ("a.md", "const a = 3;", "const a = 5;"),
        ("a.css", "gap: 4px;", "gap: 8rem;"),
        ("a.css", "gap: 4px;", "width: 8px;"),
        ("a.css", "color: #000;", "color: #fff;"),
    ] {
        let item = single(&replace(path, old, new));
        assert!(
            matches!(item.view, Node::Code { .. }) && item.details.is_none(),
            "{new}"
        );
    }
}

#[test]
fn partial_inconsistent_or_repeated_edits_cannot_be_promoted() {
    let diff = "-const a = 3;\n+const a = 5;";
    let mut call = completed("Edit", json!({"file_path":"src/app.ts"}));
    call.display = Some(json!({"detail":"diff","additions":1,"deletions":1}));
    for output in [
        format!("… earlier output omitted …\n{diff}"),
        format!("{diff}\n… 2 more lines"),
        format!("@@ -1,5 +1,5 @@\n{diff}"),
        format!("--- a/other.ts\n+++ b/other.ts\n{diff}"),
        format!("{diff}\n+extra();"),
        "-const a = 3;\n same\n+const a = 5;".into(),
        "@@ -1 +0,0 @@\n-const a = 3;\n@@ -10,0 +10 @@\n+const a = 5;".into(),
    ] {
        call.output = output;
        assert!(single(&call).details.is_none(), "{}", call.output);
    }
    call.output = diff.into();
    call.display = Some(json!({"detail":"diff","additions":2,"deletions":1}));
    assert!(single(&call).details.is_none());
    call.display = Some(json!({"detail":"diff"}));
    call.input = json!({"file_path":"src/app.ts","replace_all":true}).to_string();
    assert!(single(&call).details.is_none());
    let first = replace("src/app.ts", "const a = 3;", "const a = 5;");
    let second = replace("src/app.ts", "const a = 5;", "const a = 6;");
    let other = replace("src/b.ts", "const b = 3;", "const b = 4;");
    let skipped = completed("Write", json!({"file_path":".env"}));
    for extra in [&second, &other, &skipped] {
        let (items, _) = showcase("Değişti.", &[&first, extra]);
        assert!(items.iter().all(|item| item.details.is_none()));
    }
}

#[test]
fn conflicting_tool_metadata_does_not_authorize_a_literal_explanation() {
    for (input, display) in [
        (
            json!({"file_path":"app.ts"}),
            json!({"detail":"diff","additions":3}),
        ),
        (
            json!({"file_path":"app.ts"}),
            json!({"detail":"diff","locations":[{"path":"other.ts"}]}),
        ),
        (json!({"paths":["app.ts", null]}), json!({"detail":"diff"})),
        (
            json!({"file_path":"app.ts","old_string":"const x = 3;","new_string":"const x = 7;"}),
            json!({"detail":"diff"}),
        ),
    ] {
        let mut call = completed("Edit", input);
        call.display = Some(display);
        call.output = "-const x = 3;\n+const x = 5;".into();
        assert!(single(&call).details.is_none(), "{call:?}");
    }
}

#[test]
fn patch_and_file_change_arrays_use_the_same_literal_evidence() {
    let patch = completed(
        "apply_patch",
        json!({"patch":"*** Begin Patch\n*** Update File: a.rs\n@@\n-const LIMIT: usize = 0;\n+const LIMIT: usize = 3;\n*** End Patch"}),
    );
    let item = single(&patch);
    assert!(item.title.contains("LIMIT") && item.summary.contains("+3"));
    assert!(matches!(item.view, Node::Canvas { ref shapes, .. }
        if shapes.iter().filter(|s| matches!(s, Shape::Circle { color: ThemeColor::Accent, .. })).count() == 3));

    let change = completed(
        "fileChange",
        json!([{"path":"src/app.ts","kind":{"type":"update"},"diff":"-export const wait: number = 600;\n+export const wait: number = 100;"}]),
    );
    let item = single(&change);
    assert!(item.summary.contains("−500"));
    assert!(matches!(&item.view, Node::Grid { children, .. }
        if matches!(&children[2], Node::Stat { value, .. } if value == "−500")));
}

#[test]
fn sensitive_declarations_never_appear_in_the_title_or_details() {
    for key in [
        "apiKey",
        "accessToken",
        "password",
        "pin",
        "otp",
        "passcode",
        "userPin",
        "auth_code",
        "access_key",
        "ŞİFRE",
    ] {
        let item = single(&replace(
            "config.ts",
            &format!("const {key} = 1234;"),
            &format!("const {key} = 2345;"),
        ));
        assert!(
            matches!(item.view, Node::Text { .. }) && item.details.is_none(),
            "{key}"
        );
        assert!(!format!("{item:?}").contains("2345"));
    }
}

#[test]
fn a_credential_in_the_path_or_a_shell_payload_cannot_supply_a_preview() {
    let path = format!("src/sk-{}.ts", "x".repeat(20));
    let private = replace(&path, "const a = 1;", "const a = 2;");
    assert!(explain("Bitti.", &[&private]).is_none());
    for name in ["run_command", "shell_command"] {
        let mut shell = completed(name, json!({"path":"src/a.ts"}));
        shell.display = Some(json!({"kind":"edit", "detail":"diff"}));
        shell.output = "-const a = 1;\n+const a = 2;".into();
        assert!(explain("Bitti.", &[&shell]).is_none());
    }
}

#[test]
fn named_image_pairs_use_their_real_paths_and_put_before_first() {
    for (old, new) in [
        ("art/hero-before.png", "art/hero-after.png"),
        ("assets/old_logo.svg", "assets/new_logo.svg"),
        ("önce.webp", "sonra.webp"),
        ("üst.eski.jpg", "üst.yeni.jpg"),
        ("ESKİ.jpg", "YENİ.jpg"),
    ] {
        let call = completed("fileChange", json!({"paths":[new, old]}));
        let (items, compare) = showcase("Hazır.", &[&call]);
        assert!(compare);
        for (item, label, path) in [(&items[0], "Önce", old), (&items[1], "Sonra", new)] {
            assert_eq!(item.title, label);
            assert!(matches!(&item.view, Node::File { path: p, .. } if p == path));
            assert!(item.summary.contains(path.rsplit('/').next().unwrap()));
        }
    }
}

#[test]
fn a_matching_pair_leads_other_edits_without_losing_the_source_file() {
    let css = replace("styles.css", "gap: 8px;", "gap: 16px;");
    let before = completed("Write", json!({"file_path":"panel-before.png"}));
    let mut after = completed("Write", json!({"file_path":"panel-after.png"}));
    let (items, compare) = showcase("Hazır.", &[&css, &after, &before]);
    assert!(compare);
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].title, "Önce");
    assert_eq!(items[1].title, "Sonra");
    assert_eq!(items[2].title, "styles.css");
    assert!(matches!(items[2].view, Node::Code { .. }));

    after.state = ToolState::Failed;
    let (items, compare) = showcase("Sonra yok.", &[&after, &before]);
    assert!(!compare);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "panel-before.png");
}

#[test]
fn unrelated_images_and_other_artifacts_keep_their_original_order_and_labels() {
    for paths in [
        ["hero-after.png", "menu-before.png"],
        ["one/new.png", "two/old.png"],
        ["newspaper.png", "oldspaper.png"],
        ["after.mp4", "before.mp4"],
        ["new.png", "old.svg"],
        ["new.png", "old-alt.png"],
        ["new-alt.png", "old.png"],
        ["new-old.png", "old-old.png"],
        ["new.png", "/old.png"],
    ] {
        let call = completed("fileChange", json!({"paths":paths}));
        let (items, compare) = showcase("Hazır.", &[&call]);
        assert!(compare);
        assert_eq!(items[0].title, paths[0].rsplit('/').next().unwrap());
        assert_eq!(items[1].title, paths[1].rsplit('/').next().unwrap());
    }
}
