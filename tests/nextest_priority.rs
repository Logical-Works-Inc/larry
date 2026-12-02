//! Every name in the suite's first-start filter still names a test.
//!
//! Source: larry#415. The longest tests start first so none is the suite's tail (`priority` in
//! `.config/nextest.toml`); a renamed test leaves the filter silently and starts last again.

use std::error::Error;
use std::fs;
use std::path::Path;

#[path = "support/rust_files.rs"]
mod rust_files;

/// What every test returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The alternation inside the one `test(/.../)` filter whose override sets a priority.
fn priority_names(config: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let joined = config.replace("\\\n", "");
    let raised = joined
        .split("[[profile.default.overrides]]")
        .find(|block| block.contains("priority"))
        .ok_or("no override sets a priority")?;
    let (_, after) = raised
        .split_once("test(/")
        .ok_or("the priority filter is not a test(/.../) regex")?;
    let (alternation, _) = after
        .split_once("/)")
        .ok_or("the priority filter's regex is not closed")?;
    Ok(alternation.split('|').map(str::to_owned).collect())
}

/// The name of each `fn` declared in `text`.
fn function_names(text: &str) -> impl Iterator<Item = &str> {
    text.split("fn ").skip(1).filter_map(|after| {
        let end =
            after.find(|character: char| !(character.is_alphanumeric() || character == '_'))?;
        after.get(..end).filter(|name| !name.is_empty())
    })
}

/// Each name the priority filter lists is part of a function name in the tree, so the
/// override still raises the test it was written for; fails naming every name that matches
/// none. A continued TOML line joins, and a filter that is no regex is refused.
#[test]
fn every_priority_pattern_names_a_test_in_the_tree() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let names = priority_names(&fs::read_to_string(root.join(".config/nextest.toml"))?)?;
    assert!(names.len() >= 10, "the filter lists {} names", names.len());
    let roots = vec![root.join("src"), root.join("crates"), root.join("tests")];
    let mut functions = Vec::new();
    for source in rust_files::rust_files(roots)? {
        let text = fs::read_to_string(&source)?;
        functions.extend(function_names(&text).map(str::to_owned));
    }
    let orphans: Vec<&String> = names
        .iter()
        .filter(|name| {
            !functions
                .iter()
                .any(|function| function.contains(name.as_str()))
        })
        .collect();
    assert!(orphans.is_empty(), "no test holds these names: {orphans:?}");
    let continued = "[[profile.default.overrides]]\nfilter = \"test(/a|\\\nb/)\"\npriority = 1";
    assert_eq!(
        priority_names(continued)?,
        ["a", "b"],
        "a continued line joins"
    );
    let plain = "[[profile.default.overrides]]\nfilter = \"x\"\npriority = 1";
    assert!(priority_names(plain).is_err(), "no regex, no names");
    Ok(())
}
