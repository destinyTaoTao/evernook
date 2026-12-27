mod common;
use common::Fixture;
use serde_json::json;
use std::{fs, path::PathBuf};

fn export(f: &Fixture, automatic: bool, name: &str) -> PathBuf {
    let files = f.owner("export", json!({"automatic":automatic})).unwrap();
    let path = PathBuf::from(files[name].as_str().unwrap());
    assert_eq!(path, f.ledger.root.join("views").join(format!("{name}.md")));
    path
}

#[test]
fn markdown_edits_are_revision_checked_and_automatic_refresh_leaves_local_drafts_intact() {
    let f = Fixture::create();
    let file = export(&f, true, "SOUL");
    let before = fs::read_to_string(&file).unwrap();
    let edited = before
        .replace("<!-- end edit -->", "本机的合成设定\n<!-- end edit -->")
        .replace('\n', "\r\n");
    fs::write(&file, &edited).unwrap();
    export(&f, true, "SOUL");
    assert_eq!(fs::read_to_string(&file).unwrap(), edited);
    let id = f.owner("import", json!({"view":"SOUL"})).unwrap()["id"].clone();
    let context = f.recall("context", json!({"query":""})).unwrap();
    assert_eq!(context["soul"][0]["id"], id);
    assert_eq!(context["soul"][0]["text"], "本机的合成设定");
    assert_eq!(
        f.owner("import", json!({"view":"SOUL"})).unwrap_err().0,
        "view_revision_conflict"
    );
    f.adopt("soul", "tone", "请不要催促", json!({}));
    let source =
        f.recall("context", json!({"query":""})).unwrap()["soul"][0]["sources"][0]["id"].clone();
    export(&f, true, "SOUL");
    let refreshed = fs::read_to_string(&file).unwrap();
    assert!(refreshed.contains("请不要催促"));
    assert!(refreshed.contains("本机的合成设定"));
    assert!(refreshed.contains(source.as_str().unwrap()));
    let untouched = f.owner("import", json!({"view":"ACTIVE"})).unwrap_err();
    assert_eq!(untouched.0, "view_not_editable");
}

#[test]
fn manual_settings_round_trip_even_after_aging_out_of_the_recent_list() {
    let f = Fixture::create();
    for (view, kind) in [("SOUL", "soul"), ("USER", "user")] {
        let file = export(&f, true, view);
        let manual = format!("本机合成设定 {view}");
        let draft = fs::read_to_string(&file)
            .unwrap()
            .replace("<!-- end edit -->", &format!("{manual}\n<!-- end edit -->"));
        fs::write(&file, draft).unwrap();
        let import = || f.owner("import", json!({"view":view}));
        import().unwrap();
        for i in 0..40 {
            f.adopt(
                kind,
                &format!("setting{i}"),
                &format!("设置 {i}"),
                json!({}),
            );
        }
        export(&f, true, view);
        let refreshed = fs::read_to_string(&file).unwrap();
        assert_eq!(refreshed.matches(&manual).count(), 1);
        assert!(refreshed.contains("### setting39"));
        let imported = import().unwrap();
        let item = f
            .ledger
            .read(|db| evernook_memory::current(db, kind, "owner", &evernook_storage::now(), 0))
            .unwrap()
            .unwrap();
        assert_eq!(item["id"], imported["id"]);
        assert_eq!(item["body"], manual);
        assert_eq!(import().unwrap_err().0, "view_revision_conflict");
    }
}

#[test]
fn current_normal_topic_index_is_escaped_and_disappears_after_withdrawal() {
    let f = Fixture::create();
    f.owner("note", json!({"text":"不能外显","privacy":"private"}))
        .unwrap();
    let note = f
        .owner(
            "note",
            json!({"text":"<b> | [样板] *选项* _字段_ & 备注","topic":"工作项目"}),
        )
        .unwrap();
    let path = export(&f, false, "MEMORY");
    let contents = fs::read_to_string(&path).unwrap();
    assert!(contents.contains("| 工作项目 | 1 |"));
    assert!(contents.contains(r"&lt;b&gt; \| \[样板\] \*选项\* \_字段\_ &amp; 备注"));
    assert!(!contents.contains("不能外显"));
    assert_eq!(
        f.owner("import", json!({"view":"MEMORY"})).unwrap_err().0,
        "view_not_editable"
    );
    f.ledger.hide(note["id"].as_str().unwrap(), false).unwrap();
    export(&f, true, "MEMORY");
    assert!(!fs::read_to_string(&path).unwrap().contains("工作项目"));
}

#[test]
fn unsafe_or_malformed_view_data_does_not_change_the_owner_profile() {
    let f = Fixture::create();
    let import = || f.owner("import", json!({"view":"USER"}));
    assert_eq!(import().unwrap_err().0, "view_not_found");
    let path = export(&f, false, "USER");
    let before = fs::read_to_string(&path).unwrap();
    for (text, reason) in [
        ("<!-- edit -->", "invalid_view"),
        ("纯文本", "invalid_view"),
    ] {
        fs::write(&path, text).unwrap();
        assert_eq!(import().unwrap_err().0, reason);
    }
    let sensitive = before.replace("<!-- end edit -->", "口令：合成示例\n<!-- end edit -->");
    fs::write(&path, sensitive).unwrap();
    assert_eq!(import().unwrap_err().0, "sensitive_draft");
    fs::write(&path, vec![b'X'; 262145]).unwrap();
    assert_eq!(import().unwrap_err().0, "invalid_view");
    assert_eq!(
        f.recall("context", json!({"query":""})).unwrap()["user"],
        json!([])
    );
    fs::write(&path, &before).unwrap();
    f.adopt("user", "setting", "偏好使用合成样本", json!({}));
    assert_eq!(import().unwrap_err().0, "view_revision_conflict");
}

#[test]
fn unchanged_background_export_does_not_create_a_database_commit() {
    let f = Fixture::create();
    export(&f, true, "USER");
    let monitor =
        rusqlite::Connection::open(f.ledger.root.join(evernook_storage::DATABASE)).unwrap();
    let revision = || {
        monitor
            .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let before = revision();
    export(&f, true, "USER");
    assert_eq!(before, revision());
}
