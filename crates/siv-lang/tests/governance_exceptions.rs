use siv_ir::ast::Declaration;
use siv_lang::parse_file;

#[test]
fn accepts_legacy_named_and_concrete_exceptions_together() {
    let fp = format!("sha256:{}", "a".repeat(64));
    let f = parse_file("exceptions.siv", &format!(r#"exceptions p {{
        except app.state for table because "old"
        except legacy on app.state for table when name == "x" because "migration"
          metadata {{ expires = "2020-01-01" }} comment "2020" by "ana" "one" comment "2021" by "ana" "two"
        except secret on app.detect fingerprint "{fp}" because "test"
    }}"#)).unwrap();
    let Declaration::Exceptions(d) = &f.declarations[0] else {
        panic!()
    };
    assert_eq!(d.items[0].name, None);
    assert_eq!(d.items[1].metadata["expires"], "2020-01-01");
    assert_eq!(d.items[1].comments.len(), 2);
    assert_eq!(d.items[2].fingerprint.as_ref(), Some(&fp));
    assert!(
        parse_file(
            "e",
            r#"exceptions p { except foo on r fingerprint "sha256:ab" because "x" }"#
        )
        .is_err()
    );
    assert!(parse_file("e",r#"exceptions p { except foo on r for x because "x" except foo on s for x because "y" }"#).is_err());
}
