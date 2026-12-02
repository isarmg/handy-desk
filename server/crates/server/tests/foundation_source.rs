#[test]
fn embedded_foundation_uses_the_workspace_package() {
    let lockfile = include_str!("../../../Cargo.lock");
    let packages = lockfile
        .split("[[package]]")
        .filter(|package| {
            package
                .lines()
                .any(|line| line.trim() == r#"name = "server-foundation""#)
        })
        .collect::<Vec<_>>();
    assert_eq!(packages.len(), 1);
    assert!(
        !packages[0]
            .lines()
            .any(|line| line.trim().starts_with("source ="))
    );
}
