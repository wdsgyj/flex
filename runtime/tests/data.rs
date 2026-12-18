use flex_runtime::data::*;

fn checked_runtime() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        flex_runtime::bootstrap::shared()
            .execute(1, 0, br#"{"resources":{"data":{"validate_data":true}}}"#)
            .unwrap();
    });
}

fn error<T>(r: Result<T>, expected: Error) {
    match r {
        Err(e) => assert_eq!(e, expected),
        Ok(_) => panic!("expected {expected:?}"),
    }
}

#[test]
fn strict_types_missing_null_and_nested_views() {
    checked_runtime();
    let root = build_map(Limits::default(), |m| {
        m.put_null("null")?;
        m.put_bool("bool", true)?;
        m.put_int64("int", 7)?;
        m.put_float64("float", 7.0)?;
        m.put_string("text", "你好\0😀")?;
        m.put_bytes("bytes", &[0, 255, 3])?;
        m.put_map("map", |m| m.put_int64("n", -2))?;
        m.put_list("list", |l| {
            l.add_map(|m| m.put_string("x", "alive"))?;
            l.add_null()
        })?;
        m.put_int64_list("ints", &[i64::MIN, i64::MAX])?;
        m.put_float64_list("floats", &[-0.0, f64::INFINITY])
    })
    .unwrap();
    assert_eq!(root.len(), 10);
    assert!(root.is_null("null").unwrap());
    assert!(root.contains_key("null").unwrap());
    assert!(!root.contains_key("missing").unwrap());
    error(root.is_null("missing"), Error::MissingKey);
    error(root.get_int64("null"), Error::TypeMismatch);
    error(root.get_float64("int"), Error::TypeMismatch);
    error(root.get_int64("float"), Error::TypeMismatch);
    error(root.get_bool("int"), Error::TypeMismatch);
    error(root.get_string("bytes"), Error::TypeMismatch);
    assert_eq!(root.get_int64_or("absent", 42).unwrap(), 42);
    error(root.get_int64_or("null", 42), Error::TypeMismatch);
    assert_eq!(root.index_of("missing").unwrap(), None);
    let at = |key| root.index_of(key).unwrap().unwrap();
    assert!(root.is_null_at(at("null")).unwrap());
    assert!(!root.is_null_at(at("int")).unwrap());
    assert_eq!(root.type_at(at("text")).unwrap(), FlexType::String);
    assert_eq!(root.get_int64_at(at("int")).unwrap(), 7);
    assert_eq!(root.get_float64_at(at("float")).unwrap(), 7.0);
    assert!(root.get_bool_at(at("bool")).unwrap());
    error(root.get_float64_at(at("int")), Error::TypeMismatch);
    error(root.get_int64_at(at("float")), Error::TypeMismatch);
    error(root.get_int64_at(at("null")), Error::TypeMismatch);
    error(root.get_float64_at(at("null")), Error::TypeMismatch);
    error(root.get_bool_at(at("null")), Error::TypeMismatch);
    error(root.get_map_at(at("null")), Error::TypeMismatch);
    error(root.get_list_at(at("null")), Error::TypeMismatch);
    error(root.get_string_at(at("null")), Error::TypeMismatch);
    error(root.get_bytes_at(at("null")), Error::TypeMismatch);
    error(root.get_int64_list_at(at("null")), Error::TypeMismatch);
    error(root.get_float64_list_at(at("null")), Error::TypeMismatch);
    for invalid in [root.len(), usize::MAX] {
        error(root.type_at(invalid), Error::IndexOutOfRange);
        error(root.is_null_at(invalid), Error::IndexOutOfRange);
        error(root.get_int64_at(invalid), Error::IndexOutOfRange);
        error(root.get_float64_at(invalid), Error::IndexOutOfRange);
        error(root.get_bool_at(invalid), Error::IndexOutOfRange);
        error(root.get_map_at(invalid), Error::IndexOutOfRange);
        error(root.get_list_at(invalid), Error::IndexOutOfRange);
        error(root.get_string_at(invalid), Error::IndexOutOfRange);
        error(root.get_bytes_at(invalid), Error::IndexOutOfRange);
        error(root.get_int64_list_at(invalid), Error::IndexOutOfRange);
        error(root.get_float64_list_at(invalid), Error::IndexOutOfRange);
    }
    let (text, bytes, map, list, ints, floats) = (
        root.get_string_at(at("text")).unwrap(),
        root.get_bytes_at(at("bytes")).unwrap(),
        root.get_map_at(at("map")).unwrap(),
        root.get_list_at(at("list")).unwrap(),
        root.get_int64_list_at(at("ints")).unwrap(),
        root.get_float64_list_at(at("floats")).unwrap(),
    );
    let grandchild = list.get_map(0).unwrap().get_string("x").unwrap();
    drop(root);
    drop(list);
    assert_eq!(text.as_str(), "你好\0😀");
    assert_eq!(bytes.as_slice(), &[0, 255, 3]);
    assert_eq!(map.get_int64("n").unwrap(), -2);
    assert_eq!(grandchild.as_str(), "alive");
    assert_eq!(ints.get(1).unwrap(), i64::MAX);
    assert_eq!(floats.get(0).unwrap().to_bits(), (-0.0f64).to_bits());
    error(ints.get(2), Error::IndexOutOfRange);
}

#[test]
fn integer_float_widths_and_empty_collections() {
    checked_runtime();
    let ints = [
        i64::MIN,
        i32::MIN as i64 - 1,
        i32::MIN as i64,
        -32769,
        -32768,
        -129,
        -128,
        0,
        127,
        128,
        32767,
        32768,
        i32::MAX as i64,
        i32::MAX as i64 + 1,
        i64::MAX,
    ];
    for x in ints {
        let l = build_list(Limits::default(), |l| {
            l.add_int64(x)?;
            l.add_int64_list(&[x])
        })
        .unwrap();
        assert_eq!(l.get_int64(0).unwrap(), x);
        assert_eq!(l.get_int64_list(1).unwrap().get(0).unwrap(), x);
    }
    for x in [
        0.0,
        -0.0,
        1.5,
        f64::MIN,
        f64::MAX,
        f64::MIN_POSITIVE,
        f64::from_bits(1),
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::from_bits(0x7ff8_1234_5678_9012),
    ] {
        let l = build_list(Limits::default(), |l| {
            l.add_float64(x)?;
            l.add_float64_list(&[x])
        })
        .unwrap();
        assert_eq!(l.get_float64(0).unwrap().to_bits(), x.to_bits());
        assert_eq!(
            l.get_float64_list(1).unwrap().get(0).unwrap().to_bits(),
            x.to_bits()
        );
    }
    let m = build_map(Limits::default(), |m| {
        m.put_map("m", |_| Ok(()))?;
        m.put_list("l", |_| Ok(()))?;
        m.put_int64_list("i", &[])?;
        m.put_float64_list("f", &[])?;
        m.put_string("s", "")?;
        m.put_bytes("b", &[])
    })
    .unwrap();
    assert!(m.get_map("m").unwrap().is_empty());
    assert!(m.get_list("l").unwrap().is_empty());
    assert!(m.get_int64_list("i").unwrap().is_empty());
    assert!(m.get_float64_list("f").unwrap().is_empty());
    assert!(m.get_string("s").unwrap().is_empty());
    assert!(m.get_bytes("b").unwrap().is_empty());
    assert!(build_map(Limits::default(), |_| Ok(())).unwrap().is_empty());
    assert!(
        build_list(Limits::default(), |_| Ok(()))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn keys_match_exact_utf8_and_sort_without_language_strings() {
    checked_runtime();
    let keys = [
        "", "a", "aa", "A", "é", "e\u{301}", "设置", "😀", "a😀", "a设置",
    ];
    let m = build_map(Limits::default(), |m| {
        for (i, k) in keys.iter().enumerate() {
            m.put_int64(k, i as i64)?;
        }
        Ok(())
    })
    .unwrap();
    for (i, k) in keys.iter().enumerate() {
        assert_eq!(m.get_int64(k).unwrap(), i as i64);
    }
    let mut sorted = keys.to_vec();
    sorted.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    for (i, k) in sorted.iter().enumerate() {
        assert_eq!(m.key_at(i).unwrap().as_str(), *k);
        assert_eq!(m.index_of(k).unwrap(), Some(i));
        assert_eq!(m.get_int64_at(i).unwrap(), m.get_int64(k).unwrap());
    }
    error(m.key_at(keys.len()), Error::IndexOutOfRange);
    error(m.get_int64("a\0"), Error::InvalidString);
    error(m.index_of("a\0"), Error::InvalidString);
    error(
        build_map(Limits::default(), |m| m.put_null("a\0b")),
        Error::InvalidString,
    );
    error(
        build_map(Limits::default(), |m| {
            m.put_int64("x", 1)?;
            let _ = m.put_int64("x", 2);
            Ok(())
        }),
        Error::DuplicateKey,
    );
}

#[test]
fn builders_expire_poison_on_errors_and_cannot_edit_suspended_parent() {
    checked_runtime();
    let mut saved = None;
    let mut nested = None;
    build_map(Limits::default(), |m| {
        saved = Some(m.clone());
        m.put_map("child", |c| {
            nested = Some(c);
            Ok(())
        })?;
        error(
            nested.as_ref().unwrap().put_null("late"),
            Error::BuilderEnded,
        );
        Ok(())
    })
    .err()
    .expect("swallowed mutation error poisons build");
    error(saved.unwrap().put_null("late"), Error::BuilderEnded);
    let mut good = None;
    let map = build_map(Limits::default(), |m| {
        good = Some(m.clone());
        m.put_string("s", "published")
    })
    .unwrap();
    error(good.unwrap().put_null("late"), Error::BuilderEnded);
    assert_eq!(map.get_string("s").unwrap().as_str(), "published");
    error(
        build_map(Limits::default(), |m| {
            m.put_map("c", |_| {
                error(m.put_null("bad"), Error::BuilderScope);
                Ok(())
            })
        }),
        Error::BuilderScope,
    );
    error(
        build_list(Limits::default(), |_| Err(Error::BuilderAborted)),
        Error::BuilderAborted,
    );
}

#[test]
fn growth_and_owned_import_keep_bytes_and_children_stable() {
    checked_runtime();
    let m = build_map(Limits::default(), |m| {
        m.put_string("first", "small")?;
        for i in 0..2000 {
            m.put_string(&format!("key{i}"), &"x".repeat(i % 300))?;
        }
        Ok(())
    })
    .unwrap();
    let bytes = m.wire_bytes().to_vec();
    let ptr = bytes.as_ptr();
    let imported = FlexMap::from_owned(bytes, Limits::default()).unwrap();
    assert_eq!(imported.wire_bytes().as_ptr(), ptr);
    let s = imported.get_string("first").unwrap();
    drop(imported);
    assert_eq!(s.as_str(), "small");
    for i in 0..2000 {
        assert_eq!(m.get_string(&format!("key{i}")).unwrap().len(), i % 300);
    }
    std::thread::spawn(move || assert_eq!(s.as_str(), "small"))
        .join()
        .unwrap();
}

fn nested(l: ListBuilder, n: usize) -> Result<()> {
    if n == 0 {
        l.add_int64(1)
    } else {
        l.add_list(|l| nested(l, n - 1))
    }
}

#[test]
fn depth_size_collection_and_work_limits_are_enforced() {
    checked_runtime();
    let limited = Limits {
        max_depth: 4,
        ..Limits::default()
    };
    assert!(build_list(limited, |l| nested(l, 3)).is_ok());
    error(
        build_list(limited, |l| nested(l, 4)),
        Error::ResourceExhausted,
    );
    let deep = build_list(Limits::default(), |l| nested(l, 4)).unwrap();
    error(
        FlexList::from_bytes(deep.wire_bytes(), limited),
        Error::ResourceExhausted,
    );
    let size = Limits {
        max_bytes: 32,
        ..Limits::default()
    };
    error(
        build_map(size, |m| m.put_string("k", &"x".repeat(32))),
        Error::ResourceExhausted,
    );
    error(
        build_map(size, |m| m.put_null(&"x".repeat(32))),
        Error::ResourceExhausted,
    );
    let elements = Limits {
        max_elements: 1,
        ..Limits::default()
    };
    error(
        build_list(elements, |l| {
            l.add_null()?;
            l.add_null()
        }),
        Error::ResourceExhausted,
    );
    error(
        build_list(elements, |l| l.add_int64_list(&[1, 2])),
        Error::ResourceExhausted,
    );
    error(
        build_map(
            Limits {
                max_work: 1,
                ..Limits::default()
            },
            |m| m.put_null("k"),
        ),
        Error::ResourceExhausted,
    );
    error(
        FlexList::from_bytes(
            deep.wire_bytes(),
            Limits {
                max_work: 1,
                ..Limits::default()
            },
        ),
        Error::ResourceExhausted,
    );
    for max_depth in [0, u32::MAX as usize + 1, usize::MAX] {
        error(
            build_list(
                Limits {
                    max_depth,
                    ..Limits::default()
                },
                |_| Ok(()),
            ),
            Error::InvalidData,
        );
    }
}

// Independently generated upstream binaries are fixed regressions, not our
// encoder's own output. The Python cross-check additionally verifies both ways.
#[test]
fn upstream_fixed_fixtures() {
    checked_runtime();
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/data/wire");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(base.join("cases.json")).unwrap()).unwrap();
    for case in manifest["cases"].as_array().unwrap() {
        let name = case["file"].as_str().unwrap();
        let bytes = std::fs::read(base.join(name)).unwrap();
        if case["error"].as_u64() == Some(21) {
            error(
                FlexMap::from_bytes(&bytes, Limits::default()),
                Error::UnsupportedType,
            );
            continue;
        }
        let map = FlexMap::from_bytes(&bytes, Limits::default())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        check_map(&map, &case["value"]);
    }
}

fn check_map(map: &FlexMap, model: &serde_json::Value) {
    let entries = model[1].as_array().unwrap();
    assert_eq!(map.len(), entries.len());
    for e in entries {
        let key = e[0].as_str().unwrap();
        check_value(map, key, &e[1]);
    }
}

fn check_value(m: &FlexMap, k: &str, v: &serde_json::Value) {
    match v[0].as_str().unwrap() {
        "n" => assert!(m.is_null(k).unwrap()),
        "b" => assert_eq!(m.get_bool(k).unwrap(), v[1].as_bool().unwrap()),
        "i" => assert_eq!(m.get_int64(k).unwrap(), v[1].as_i64().unwrap()),
        "f" => assert_eq!(m.get_float64(k).unwrap(), v[1].as_f64().unwrap()),
        "s" => assert_eq!(m.get_string(k).unwrap().as_str(), v[1].as_str().unwrap()),
        "x" => assert_eq!(
            m.get_bytes(k).unwrap().as_slice(),
            v[1].as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_u64().unwrap() as u8)
                .collect::<Vec<_>>()
        ),
        "m" => check_map(&m.get_map(k).unwrap(), v),
        "l" => {
            let l = m.get_list(k).unwrap();
            assert_eq!(l.len(), v[1].as_array().unwrap().len());
            for (i, v) in v[1].as_array().unwrap().iter().enumerate() {
                check_list_value(&l, i, v);
            }
        }
        "il" => {
            let l = m.get_int64_list(k).unwrap();
            for (i, n) in v[1].as_array().unwrap().iter().enumerate() {
                assert_eq!(l.get(i).unwrap(), n.as_i64().unwrap());
            }
            assert_eq!(l.len(), v[1].as_array().unwrap().len());
        }
        "fl" => {
            let l = m.get_float64_list(k).unwrap();
            for (i, n) in v[1].as_array().unwrap().iter().enumerate() {
                assert_eq!(l.get(i).unwrap(), n.as_f64().unwrap());
            }
            assert_eq!(l.len(), v[1].as_array().unwrap().len());
        }
        t => panic!("fixture type {t}"),
    }
}

fn check_list_value(l: &FlexList, i: usize, v: &serde_json::Value) {
    match v[0].as_str().unwrap() {
        "n" => assert!(l.is_null(i).unwrap()),
        "b" => assert_eq!(l.get_bool(i).unwrap(), v[1].as_bool().unwrap()),
        "i" => assert_eq!(l.get_int64(i).unwrap(), v[1].as_i64().unwrap()),
        "f" => assert_eq!(l.get_float64(i).unwrap(), v[1].as_f64().unwrap()),
        "s" => assert_eq!(l.get_string(i).unwrap().as_str(), v[1].as_str().unwrap()),
        "m" => check_map(&l.get_map(i).unwrap(), v),
        "l" => {
            let c = l.get_list(i).unwrap();
            for (i, v) in v[1].as_array().unwrap().iter().enumerate() {
                check_list_value(&c, i, v);
            }
        }
        t => panic!("fixture list type {t}"),
    }
}

fn traverse_map(m: &FlexMap) {
    for i in 0..m.len() {
        let k = m.key_at(i).unwrap();
        let s = k.as_str();
        match m.type_of(s).unwrap() {
            FlexType::Null => assert!(m.is_null(s).unwrap()),
            FlexType::Bool => {
                m.get_bool(s).unwrap();
            }
            FlexType::Int64 => {
                m.get_int64(s).unwrap();
            }
            FlexType::Float64 => {
                m.get_float64(s).unwrap();
            }
            FlexType::String => {
                m.get_string(s).unwrap().as_str();
            }
            FlexType::Bytes => {
                m.get_bytes(s).unwrap().as_slice();
            }
            FlexType::Map => traverse_map(&m.get_map(s).unwrap()),
            FlexType::List => traverse_list(&m.get_list(s).unwrap()),
            FlexType::Int64List => {
                let l = m.get_int64_list(s).unwrap();
                for i in 0..l.len() {
                    l.get(i).unwrap();
                }
            }
            FlexType::Float64List => {
                let l = m.get_float64_list(s).unwrap();
                for i in 0..l.len() {
                    l.get(i).unwrap();
                }
            }
        }
    }
}

fn traverse_list(l: &FlexList) {
    for i in 0..l.len() {
        match l.type_of(i).unwrap() {
            FlexType::Null => assert!(l.is_null(i).unwrap()),
            FlexType::Bool => {
                l.get_bool(i).unwrap();
            }
            FlexType::Int64 => {
                l.get_int64(i).unwrap();
            }
            FlexType::Float64 => {
                l.get_float64(i).unwrap();
            }
            FlexType::String => {
                l.get_string(i).unwrap().as_str();
            }
            FlexType::Bytes => {
                l.get_bytes(i).unwrap().as_slice();
            }
            FlexType::Map => traverse_map(&l.get_map(i).unwrap()),
            FlexType::List => traverse_list(&l.get_list(i).unwrap()),
            FlexType::Int64List => {
                let c = l.get_int64_list(i).unwrap();
                for i in 0..c.len() {
                    c.get(i).unwrap();
                }
            }
            FlexType::Float64List => {
                let c = l.get_float64_list(i).unwrap();
                for i in 0..c.len() {
                    c.get(i).unwrap();
                }
            }
        }
    }
}

#[test]
fn bounded_deterministic_mutation_fuzz_and_truncation() {
    checked_runtime();
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/data/wire");
    let mut corpus = Vec::new();
    for entry in std::fs::read_dir(base).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().is_some_and(|e| e == "flex") {
            corpus.push(std::fs::read(p).unwrap());
        }
    }
    assert!(corpus.len() > 10);
    let limits = Limits {
        max_bytes: 16384,
        max_depth: 16,
        max_elements: 1024,
        max_work: 65536,
    };
    let validate = |b: &[u8]| {
        if let Ok(m) = FlexMap::from_bytes(b, limits) {
            traverse_map(&m);
        }
        if let Ok(l) = FlexList::from_bytes(b, limits) {
            traverse_list(&l);
        }
    };
    for b in &corpus {
        for n in 0..b.len() {
            validate(&b[..n]);
        }
    }
    let mut seed = 0x1984_526a_1357_2468u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for i in 0..60_000 {
        let mut b = corpus[next() as usize % corpus.len()].clone();
        if i % 3 == 0 {
            b.resize(next() as usize % 512, 0);
            for c in &mut b {
                *c = next() as u8;
            }
        } else {
            for _ in 0..1 + next() % 5 {
                if !b.is_empty() {
                    let n = next() as usize % b.len();
                    b[n] = next() as u8;
                }
            }
        }
        validate(&b);
    }
}
