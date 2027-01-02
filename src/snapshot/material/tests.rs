use super::*;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};

fn archive(files: &[(&str, &[u8])]) -> Archive {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir_all(source.join("data")).unwrap();
    for (name, bytes) in files {
        fs::write(source.join(name), bytes).unwrap();
    }
    let executable = source.join("program");
    fs::write(&executable, b"executable").unwrap();
    fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
    symlink("data", source.join("alias")).unwrap();
    symlink("data/input", source.join("link")).unwrap();
    let scan = tree::scan(&source, dir.path()).unwrap();
    assert!(scan.issues.is_empty());
    assert!(scan.excluded.is_empty());
    let (root, dirs) = scan.archive.manifests().unwrap();
    assert_eq!(tree::expand(&root, &dirs).unwrap(), scan.archive.tree);
    scan.archive
}

fn grant(path: &str, projection: Projection) -> Selection {
    Selection {
        path: path.into(),
        projection,
    }
}

fn json() -> Projection {
    Projection::Json {
        fields: vec!["id".into(), "unit".into()],
    }
}

fn csv() -> Projection {
    Projection::Csv {
        columns: vec!["unit".into(), "id".into()],
    }
}

#[test]
fn projects_only_selected_utf8_bytes_and_binds_the_format_and_scope() {
    let grants = [
        grant("data/input", json()),
        grant("报价.csv", csv()),
        grant("summary", Projection::Text {}),
    ];
    let mut previous: Option<(String, String)> = None;
    for private in ["private-A", "private-B"] {
        let object = format!(r#"{{"unit":"10.05","id":9,"extra":{{"list":["{private}"]}}}}"#);
        let table = format!("id,extra,unit\r\n1,{private},2.00\r\n2,{private},1.45\r\n");
        let a = archive(&[
            ("data/input", object.as_bytes()),
            ("报价.csv", table.as_bytes()),
            ("summary", "摘要\n".as_bytes()),
            ("other", private.as_bytes()),
        ]);
        let root = a.root().unwrap();
        let bundle = select(&a, &root, &grants).unwrap();
        assert_eq!(bundle.format, FORMAT);
        assert!(tree::is_hex(&bundle.digest, 64));
        assert_eq!(bundle.files.len(), grants.len());
        let expected = [
            r#"{"id":9,"unit":"10.05"}"#,
            "unit,id\n2.00,1\n1.45,2\n",
            "摘要\n",
        ];
        for ((file, selection), content) in bundle.files.iter().zip(&grants).zip(expected) {
            assert_eq!(file.path, selection.path);
            assert_eq!(file.content, content);
            assert_eq!(file.digest, tree::digest(content.as_bytes()));
        }
        let mut scope = grants.clone();
        scope[0].projection = Projection::Text {};
        assert_ne!(select(&a, &root, &scope).unwrap().digest, bundle.digest);
        if let Some((old_root, old_digest)) = previous {
            assert!(select(&a, &old_root, &grants).is_err());
            assert_eq!(bundle.digest, old_digest);
        }
        previous = Some((root, bundle.digest));
    }
}

#[test]
fn no_implicit_access_or_aliases() {
    let a = archive(&[("data/input", b"abc")]);
    let root = a.root().unwrap();
    let full = |path: &str| grant(path, Projection::Text {});
    let base = full("data/input");
    assert!(select(&a, &root, &[]).is_err());
    assert!(select(&a, &root, &[base.clone(), base.clone()]).is_err());
    assert!(validate(&[base.clone(), full("DATA/input")]).is_err());
    for path in [
        "",
        ".",
        "/data/input",
        "./data/input",
        "data//input",
        "data/../input",
        "data\\input",
        "data/in*",
        "data/INPUT",
        "data",
        "alias/input",
        "link",
        "program",
        ".git/config",
        "data/input/",
        "data/\ninput",
        "data/e\u{301}",
    ] {
        assert!(select(&a, &root, &[full(path)]).is_err(), "{path:?}");
    }
    assert!(select(&a, &root, &[base, full("missing")]).is_err());
    for raw in [
        r#"{"path":"data/input"}"#,
        r#"{"path":"data/input","projection":{}}"#,
        r#"{"path":"data/input","projection":{"kind":"text","fields":["id"]}}"#,
        r#"{"path":"data/input","projection":{"kind":"json","fields":["id"]},"all":true}"#,
    ] {
        assert!(serde_json::from_str::<Selection>(raw).is_err());
    }
}

#[test]
fn selected_blob_must_match_the_tree_even_when_its_size_matches() {
    let mut a = archive(&[("data/input", b"abc"), ("other", b"def")]);
    let root = a.root().unwrap();
    let replacement = a.blobs[&tree::digest(b"def")].clone();
    a.blobs.insert(tree::digest(b"abc"), replacement);
    assert_eq!(a.root().unwrap(), root);
    assert!(select(&a, &root, &[grant("data/input", Projection::Text {})]).is_err());
}

#[test]
fn rejects_binary_oversized_and_incomplete_batches() {
    let oversized = vec![b'a'; MAX_BYTES + 1];
    let a = archive(&[
        ("large", &oversized),
        ("with-nul", b"a\0b"),
        ("binary", b"\xff"),
        ("empty", b""),
        ("a", &oversized[1..]),
        ("b", &oversized[1..]),
        ("c", &oversized[1..]),
        ("d", &oversized[1..]),
        ("e", b"e"),
    ]);
    let root = a.root().unwrap();
    for name in ["large", "with-nul", "binary", "empty"] {
        assert!(select(&a, &root, &[grant(name, Projection::Text {})]).is_err());
    }
    let files = ["a", "b", "c", "d", "e"].map(|name| grant(name, Projection::Text {}));
    assert!(select(&a, &root, &files[..4]).is_ok());
    assert!(select(&a, &root, &files).is_err());
}

#[test]
fn rejects_ambiguous_grants_and_partial_or_ambiguous_data() {
    for names in [
        vec![],
        vec!["*"],
        vec!["id", "id"],
        vec!["ID", "id"],
        vec![""],
    ] {
        let fields: Vec<String> = names.into_iter().map(str::to_string).collect();
        assert!(validate(&[grant(
            "input",
            Projection::Json {
                fields: fields.clone()
            }
        )])
        .is_err());
        assert!(validate(&[grant("input", Projection::Csv { columns: fields })]).is_err());
    }
    let Projection::Json { fields } = json() else {
        unreachable!()
    };
    for input in [
        r#"{"id":1}"#,
        r#"{"id":1,"unit":null}"#,
        r#"{"id":1,"unit":0.1}"#,
        r#"{"id":1,"unit":""}"#,
        r#"{"id":1,"unit":{"private":"x"}}"#,
        r#"{"id":1,"unit":["x"]}"#,
        r#"{"id":1,"ID":2,"unit":"x"}"#,
        r#"{"id":1,"\u0069d":2,"unit":"x"}"#,
        r#"{"id":1,"unit":"x"}{}"#,
        r#"{"id":1,"unit":"x","unused":{"a":1,"a":2}}"#,
    ] {
        assert!(json_fields(input, &fields).is_err(), "{input}");
    }
    let Projection::Csv { columns } = csv() else {
        unreachable!()
    };
    assert_eq!(
        csv_columns("id,unit\n1,-1.05", &columns).unwrap(),
        "unit,id\n-1.05,1\n"
    );
    for input in [
        "id,unit\n",
        "id,unit\nx",
        "id,unit\n1,x,y",
        "id,unit\n1,",
        "id,id,unit\n1,2,x",
        "id,ID,unit\n1,2,x",
        "id,unit\n1,\"x,y\"",
        "id,unit\n1,\"x\n2,y\"",
        "id,unit\n1,x\r\n2,y",
        "id,extra\n1,x",
        "id,unit\n1,x\n\n",
        "id,unit\n1,=2+1",
        "id,unit\n1,-1+2",
        "id,unit\n1,x\u{2028}y",
    ] {
        assert!(csv_columns(input, &columns).is_err(), "{input:?}");
    }
}
