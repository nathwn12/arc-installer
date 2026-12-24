use arc_installer::{canonical_variant, VARIANTS};
use tear_pbt::prelude::*;

fn normalized(input: &str) -> String {
    input
        .trim()
        .to_ascii_lowercase()
        .replace(|c: char| !c.is_ascii_alphanumeric(), "-")
        .trim_matches('-')
        .to_string()
}

#[tear_pbt::test]
fn canonical_variant_contract() {
    let biased = gens::constant_from([
        "arc",
        "dark-grey",
        "arc-symbolic",
        "neutral-brown",
        "neutral-grey",
        "symbolic",
        "ARC",
        " Dark-Grey ",
        "arc_symbolic",
        "unknown",
    ])
    .map(|s| s.to_string());
    let any = gens::string().max_len(16);
    property(
        gens::frequency([(4, biased), (1, any)]),
        |_cx, input: String| {
            let norm = normalized(&input);
            match canonical_variant(&input) {
                Ok(out) => {
                    prop_assert!(
                        VARIANTS.contains(&out.as_str()),
                        "ok result must be a known variant"
                    );
                    prop_assert_eq!(canonical_variant(&out).ok(), Some(out.clone()));
                    if VARIANTS.contains(&norm.as_str()) {
                        prop_assert_eq!(out, norm);
                    }
                    if norm == "symbolic" {
                        prop_assert_eq!(out, "arc-symbolic");
                    }
                }
                Err(_) => {
                    prop_assert!(
                        !VARIANTS.contains(&norm.as_str()) && norm != "symbolic",
                        "known variant must canonicalize"
                    );
                }
            }
        },
    )
    .check();
}
