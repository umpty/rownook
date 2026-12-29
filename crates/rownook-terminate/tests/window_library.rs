//! The question at a quit hangs on a class of the window library. When an update of it renames the class or brings
//! the method itself, this fails, so that nobody finds out from a user who lost something.

use std::process::Command;

#[test]
fn the_window_library_still_has_the_class_and_not_the_method() {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--locked"])
        .output()
        .expect("cargo answers");
    assert!(output.status.success());
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).expect("json");
    let manifest = metadata["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|package| package["name"] == "tao")
        .and_then(|package| package["manifest_path"].as_str())
        .expect("the window library is a dependency");
    let source = std::path::Path::new(manifest)
        .parent()
        .expect("a directory")
        .join("src/platform_impl/macos/app_delegate.rs");
    let text = std::fs::read_to_string(&source).expect("the delegate of the window library");
    assert!(
        text.contains("name = \"TaoAppDelegateParent\""),
        "the class has another name: change rownook-terminate"
    );
    assert!(
        !text.contains("applicationShouldTerminate"),
        "the window library asks by itself now: remove rownook-terminate or make it follow"
    );
    assert!(text.contains("applicationWillTerminate"));
}
