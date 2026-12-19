use crate::test_memory::MemoryExt;
use std::collections::BTreeMap;
use std::path::Path;

use relative_path::RelativePath;
use terrarium::Memory;

use super::patch::{self, Merged};
use super::{Covers, Heuristics, Parsed, Recipe, Recipes, State, TEMPLATE, describe, save};
use crate::checksums::Algorithm::{Sha256, Sha512};

const DIR: &str = "/c/recipes";

const HELPERS: &str = r#"description = "Helpers"

[[files]]
is = "internal"
match = [
    "a",
    "b",
    "c",
]
"#;

fn load(fs: &Memory, built_in: &str) -> Recipes {
    let built_in = BTreeMap::from([(String::from("helpers"), built_in.to_owned())]);
    Recipes::load_with(&built_in, &fs.clone().into(), Path::new(DIR)).unwrap()
}

fn edit(fs: &Memory, built_in: &str, name: &str, text: &str) {
    let recipes = load(fs, built_in);
    save(
        &fs.clone().into(),
        Path::new(DIR),
        recipes.find(name),
        name,
        text,
    )
    .unwrap();
}

fn files(fs: &Memory) -> Vec<String> {
    let paths = fs.list(DIR).into_iter();
    let names = paths.map(|path| path.file_name().unwrap().to_str().unwrap().to_owned());
    names.collect()
}

#[track_caller]
fn helpers(recipes: &Recipes) -> &Recipe {
    recipes.get("helpers").unwrap()
}

#[test]
fn built_in_ones_are_valid() {
    let recipes = Recipes::load(&Memory::new().into(), Path::new(DIR)).unwrap();
    assert!(recipes.iter().count() >= 6);

    for recipe in recipes.iter() {
        assert_eq!(recipe.state, State::BuiltIn, "{}", recipe.name);
        assert!(recipe.is_used() && recipe.description.is_some());
        // What is written by the user is made to be like this.
        assert_eq!(super::normalize(&recipe.text), recipe.text);
    }
}

#[test]
fn knows_programs() {
    let h = Heuristics::built_in();

    for (name, internal, installer) in [
        ("rg", false, false),
        ("chrome-sandbox", true, false),
        ("crashpad_handler.exe", true, true),
        ("UnityCrashHandler64.exe", false, true),
        ("Setup.exe", false, true),
        ("unins000.exe", false, true),
    ] {
        assert_eq!(h.is_internal(name), internal, "{name}");
        assert_eq!(h.is_installer(name), installer, "{name}");
    }
}

#[test]
fn knows_capabilities() {
    let h = Heuristics::built_in();
    let found = h.capabilities("sniffnet").unwrap();
    assert_eq!(found.argument(), "cap_net_admin,cap_net_raw");
    assert_eq!(h.capabilities("sniffnet-tools"), None);
}

#[test]
fn knows_checksums() {
    let h = Heuristics::built_in();
    let asset = "tool-1.0-linux.tar.gz";
    let (one, many) = (Covers::One, Covers::Many);

    for (file, expected) in [
        ("SHA256SUMS", &[(many, Sha256)][..]),
        ("SHA256SUMS.txt", &[(many, Sha256)]),
        ("SHA256SUMS.Linux.x64.txt", &[(many, Sha256)]),
        ("SHASUMS256.txt", &[(many, Sha256)]),
        ("checksums.sha256", &[(many, Sha256)]),
        ("sha256.sum", &[(many, Sha256)]),
        ("sha256sum.txt", &[(many, Sha256)]),
        ("sha256sum-amd64.txt", &[(many, Sha256)]),
        ("tool_1.0_SHA256SUMS", &[(many, Sha256)]),
        ("SHA512SUMS", &[(many, Sha512)]),
        ("sha512sum.txt", &[(many, Sha512)]),
        // These do not tell, but they are not as long as each other.
        ("checksums.txt", &[(many, Sha256), (many, Sha512)]),
        (
            "gh_2.107.0_checksums.txt",
            &[(many, Sha256), (many, Sha512)],
        ),
        ("tool-1.0-linux.tar.gz.sha256", &[(one, Sha256)]),
        ("tool-1.0-linux.tar.gz.sha256sum", &[(one, Sha256)]),
        ("tool-1.0-linux.tar.gz.sha512", &[(one, Sha512)]),
        (asset, &[]),
        ("B3SUMS", &[]),
        ("SHA256SUMS.asc", &[]),
        ("SHA256SUMS.sig", &[]),
        ("checksums.txt.sigstore.json", &[]),
        ("tool-1.0-linux.sha256sum", &[]),
        ("tool-1.0-macos.tar.gz.sha256", &[]),
    ] {
        assert_eq!(h.checksums(file, asset), expected, "{file}");
    }
}

#[test]
fn knows_what_is_vendored() {
    let text = r#"
        description = "d"
        [[files]]
        is = "vendored"
        match = ["deps", "lib/extra*"]
    "#;
    let h = Heuristics::new(&[Parsed::parse(text).unwrap()]);

    for (path, expected) in [
        ("deps/a", true),
        ("a/deps", true),
        ("Deps/a", false),
        ("depsx/a", false),
        ("lib/a", false),
        ("lib/extras/a/b", true),
        ("a/lib/extras/a", false),
    ] {
        assert_eq!(h.is_vendored(RelativePath::new(path)), expected, "{path}");
    }
}

#[test]
fn knows_completions() {
    let h = Heuristics::built_in();

    for (path, inside, dest) in [
        ("complete/rg.bash", true, "bash-completion/completions/rg"),
        ("a.bash-completion", false, "bash-completion/completions/a"),
        (
            "completions/bash/rg",
            true,
            "bash-completion/completions/rg",
        ),
        (
            "completions/rg.fish",
            true,
            "fish/vendor_completions.d/rg.fish",
        ),
        ("completions/_rg", true, "zsh/site-functions/_rg"),
        ("completions/_rg.zsh", true, "zsh/site-functions/_rg"),
        ("x/rg.zsh", false, "zsh/site-functions/_rg"),
    ] {
        let path = RelativePath::new(path);
        let (command, found) = h.named_completion(path).unwrap();
        assert_eq!(found, dest, "{path}");
        assert!(["rg", "a"].contains(&command.as_str()), "{command}");
        assert_eq!(h.completion(path).is_some(), inside, "{path}");
    }

    for path in ["completions/_rg.ps1", "completions/rg", "completions/.bash"] {
        let path = RelativePath::new(path);
        assert_eq!(h.named_completion(path), None, "{path}");
    }
}

#[test]
fn invalid_ones() {
    let parse = |text: &str| describe(Parsed::parse(text).unwrap_err());

    for (files, expected) in [
        ("", "there has to be a [[files]]"),
        ("is = \"odd\"\nmatch = [\"a\"]", "unknown variant `odd`"),
        (
            "is = \"internal\"\nmatch = []",
            "nothing in one of the `match`",
        ),
        ("is = \"internal\"\nmatch = [\"a/b\"]", "never matches"),
        ("is = \"internal\"\nmatch = [\"[\"]", "is not a pattern"),
        (
            "is = \"internal\"\nmatch = [\"a\"]\nto = \"b\"",
            "`to` is only for",
        ),
        (
            "is = \"source\"\nmatch = [\"a\"]\nshell = \"zsh\"",
            "`shell` and `inside`",
        ),
        (
            "is = \"completions\"\nmatch = [\"{command}\"]",
            "`shell` is missing",
        ),
        (
            "is = \"completions\"\nshell = \"zsh\"\nmatch = [\"a\"]",
            "named after one {command}",
        ),
        (
            "is = \"completions\"\nshell = \"zsh\"\nmatch = [\"{command}*\"]",
            "named after one",
        ),
        ("is = \"shared\"\nmatch = [\"a\"]", "`to` is missing"),
        (
            "is = \"shared\"\nmatch = [\"a\"]\nto = \"../b\"",
            "is not how the path",
        ),
        (
            "is = \"shared\"\nmatch = [\"a\"]\nto = \"applications\"",
            "can be shared in",
        ),
        (
            "is = \"privileged\"\nmatch = [\"a\"]",
            "`capabilities` is missing",
        ),
        (
            "is = \"privileged\"\nmatch = [\"a\"]\ncapabilities = []",
            "expected the name",
        ),
        (
            "is = \"privileged\"\nmatch = [\"a\"]\ncapabilities = [\"b\"]",
            "\"b\" is not a capability",
        ),
        (
            "is = \"internal\"\nmatch = [\"a\"]\ncapabilities = [\"cap_bpf\"]",
            "`capabilities` is only for",
        ),
        ("is = \"vendored\"\nmatch = [\"/a\"]", "is not how the path"),
        (
            "is = \"checksums\"\nmatch = [\"a\"]",
            "`algorithm` is missing",
        ),
        (
            "is = \"checksums\"\nalgorithm = \"crc32\"\nmatch = [\"a\"]",
            "unknown variant `crc32`, expected `sha256` or `sha512`",
        ),
        (
            "is = \"source\"\nalgorithm = \"sha256\"\nmatch = [\"a\"]",
            "`algorithm` is only for",
        ),
        (
            "is = \"checksums\"\nalgorithm = \"sha256\"\nmatch = [\"a/b\"]",
            "never matches",
        ),
        (
            "is = \"checksums\"\nalgorithm = \"sha256\"\nmatch = [\"{asset}\"]",
            "something other than one {asset}",
        ),
        (
            "is = \"checksums\"\nalgorithm = \"sha256\"\nmatch = [\"{asset}.*\"]",
            "can't be a pattern",
        ),
    ] {
        let header = if files.is_empty() { "" } else { "[[files]]\n" };
        let error = parse(&format!("description = \"d\"\n{header}{files}"));
        assert!(error.contains(expected), "{files}: {error}");
    }

    let files = "[[files]]\nis = \"internal\"\nmatch = [\"a\"]";
    assert!(parse(files).contains("missing field `description`"));
    assert!(parse(&format!("description = \" \"\n{files}")).contains("`description` has to be"));
    assert!(parse(TEMPLATE).contains("`description` has to be"));
    let described = TEMPLATE.replace("\"\"", "\"d\"");
    assert_eq!(Parsed::parse(&described).unwrap().description, "d");
}

#[test]
fn patches_have_both_sides() {
    for (base, edited) in [
        (HELPERS, HELPERS.replace("\"b\"", "\"x\"").as_str()),
        ("a\n", ""),
        ("", "a\n"),
        ("a\n\n--- b\n", "a\n\n+++ c\n@@ -1 +1 @@\n"),
    ] {
        let patch = patch::create("a", base, edited);
        let sides = patch::sides(&patch).unwrap();
        assert_eq!(sides, (base.to_owned(), edited.to_owned()), "{patch}");
    }

    let patch = patch::create("a", "1\n2\n3\n", "1\n2\n4\n");

    for broken in [
        String::new(),
        patch.replace("@@ -1,", "@@ -2,"),
        patch.replace(" 1\n", ""),
        patch.replace(" 1\n", "1\n"),
    ] {
        assert!(patch::sides(&broken).is_err(), "{broken}");
    }
}

#[test]
fn changes_follow_what_is_built_in() {
    let fs = Memory::new();
    let edited = HELPERS.replace("    \"a\",\n", "    \"a\",\n    \"mine\",\n");
    edit(&fs, HELPERS, "helpers", &edited);
    assert_eq!(files(&fs), ["helpers.patch"]);

    let recipes = load(&fs, HELPERS);
    assert_eq!(helpers(&recipes).state, State::Edited);
    assert_eq!(helpers(&recipes).text, edited);

    // Something else is different in a later version.
    let newer = HELPERS.replace("Helpers", "Other helpers");
    let recipes = load(&fs, &newer);
    assert_eq!(helpers(&recipes).state, State::Edited);
    assert_eq!(
        helpers(&recipes).text,
        edited.replace("Helpers", "Other helpers")
    );
    assert!(recipes.heuristics().is_internal("mine"));

    // It has the same change by now, so there is nothing left of it.
    let recipes = load(&fs, &edited);
    assert_eq!(helpers(&recipes).state, State::BuiltIn);

    // Going back to what is built in leaves nothing behind.
    edit(&fs, HELPERS, "helpers", HELPERS);
    assert!(files(&fs).is_empty());
}

#[test]
fn conflicts_fall_back_to_what_is_built_in() {
    let fs = Memory::new();
    let edited = HELPERS.replace("\"b\"", "\"mine\"");
    edit(&fs, HELPERS, "helpers", &edited);

    let newer = HELPERS.replace("\"b\"", "\"theirs\"");
    let recipes = load(&fs, &newer);
    let recipe = helpers(&recipes);
    assert!(matches!(recipe.state, State::Conflict(..)), "{recipe:?}");
    assert_eq!(recipe.text, newer);
    assert!(recipe.is_used());
    let heuristics = recipes.heuristics();
    assert!(heuristics.is_internal("theirs") && !heuristics.is_internal("mine"));

    let text = recipe.editable().to_owned();

    for expected in [
        "<<<<<<< yours",
        "\"mine\"",
        "\"theirs\"",
        ">>>>>>> built-in",
    ] {
        assert!(text.contains(expected), "{text}");
    }

    // It still is one if that is not dealt with.
    edit(&fs, &newer, "helpers", &text);
    let recipes = load(&fs, &newer);
    assert!(matches!(helpers(&recipes).state, State::Conflict(..)));
    assert_eq!(helpers(&recipes).editable(), text);

    let resolved = HELPERS.replace("\"b\"", "\"mine\",\n    \"theirs\"");
    edit(&fs, &newer, "helpers", &resolved);
    let recipes = load(&fs, &newer);
    assert_eq!(helpers(&recipes).state, State::Edited);
    assert_eq!(helpers(&recipes).text, resolved);
}

/// Both sides are fine on their own, and so is merging them.
#[test]
fn merging_into_something_invalid_is_a_conflict() {
    let fs = Memory::new();
    let base = r#"description = "d"
[[files]]
is = "completions"
match = [
    "{command}.zsh",
]
shell = "zsh"
"#;
    let inside = "inside = [\"c\"]\n";
    let edited = base.replace("match", &format!("{inside}match"));
    edit(&fs, base, "helpers", &edited);
    assert_eq!(helpers(&load(&fs, base)).state, State::Edited);

    let newer = format!("{base}{inside}");
    let merged = match patch::merge(base, &edited, &newer) {
        Merged::Clean(text) => text,
        Merged::Conflict(text) => panic!("{text}"),
    };

    let recipes = load(&fs, &newer);
    let recipe = helpers(&recipes);
    assert!(matches!(&recipe.state, State::Conflict(reason) if reason.contains("duplicate")));
    assert_eq!(
        (recipe.text.as_str(), recipe.editable()),
        (&*newer, &*merged)
    );
    assert!(recipe.is_used());
}

#[test]
fn errors_are_kept_to_themselves() {
    let fs = Memory::new();
    edit(&fs, HELPERS, "helpers", "description = ");
    edit(&fs, HELPERS, "mine", "description = \"Mine\"");
    edit(&fs, HELPERS, "good", &HELPERS.replace("\"a\"", "\"good\""));
    fs.put(
        Path::new(DIR).join("gone.patch"),
        patch::create("gone", "a\n", HELPERS).as_bytes(),
    )
    .unwrap();
    fs.put(Path::new(DIR).join("bad name.toml"), HELPERS.as_bytes())
        .unwrap();
    fs.put(Path::new(DIR).join(".hidden.toml"), b"x").unwrap();
    fs.put(Path::new(DIR).join("notes.txt"), b"x").unwrap();

    let recipes = load(&fs, HELPERS);
    let states = recipes.iter().map(|r| (r.name.as_str(), r.summary()));
    assert_eq!(
        states.collect::<Vec<_>>(),
        [
            ("bad name", "broken"),
            ("gone", "broken"),
            ("good", "own"),
            ("helpers", "broken"),
            ("mine", "broken"),
        ]
    );

    // An error of the user is not a reason to use what they changed.
    let heuristics = recipes.heuristics();
    assert!(heuristics.is_internal("good") && !heuristics.is_internal("a"));

    // What was changed in something that is gone can be made into a new one.
    let gone = recipes.get("gone").unwrap().editable().to_owned();
    edit(&fs, HELPERS, "gone", &gone);
    assert_eq!(load(&fs, HELPERS).get("gone").unwrap().state, State::Own);
    assert!(!files(&fs).contains(&String::from("gone.patch")));

    // A patch that can't be read does not take anything away.
    fs.put(Path::new(DIR).join("helpers.patch"), b"x").unwrap();
    let recipes = load(&fs, HELPERS);
    assert!(matches!(helpers(&recipes).state, State::Conflict(..)));
    assert!(helpers(&recipes).is_used());
}

#[test]
fn own_ones_come_first() {
    let fs = Memory::new();
    let completions = |to: &str, shell: &str| {
        format!(
            "description = \"d\"\n[[files]]\nis = \"completions\"\nshell = \"{shell}\"\nmatch = [\"{to}\"]\n"
        )
    };
    edit(&fs, HELPERS, "z", &completions("{command}.sh", "zsh"));
    let recipes = load(&fs, &completions("{command}.sh", "bash"));
    let (_, dest) = recipes
        .heuristics()
        .completion(RelativePath::new("a.sh"))
        .unwrap();
    assert_eq!(dest, "zsh/site-functions/_a");
}
