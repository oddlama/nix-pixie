//! Lifetime and isolation of the per-install Nix output links.

use std::os::unix::fs::symlink;

use nix_pixie::roots::BuildRoots;

#[test]
fn installations_hold_independent_roots_until_their_end() -> anyhow::Result<()> {
    let one = BuildRoots::new()?;
    let two = BuildRoots::new()?;
    let hooks = one.link().to_owned();
    let system = one.system_link().to_owned();
    let other_output = system.with_file_name("system-1");
    for link in [&hooks, &system, &other_output, two.link()] {
        symlink("/nix/store", link)?;
    }
    drop(one);
    for link in [&hooks, &system, &other_output] {
        assert!(!link.is_symlink());
    }
    assert!(two.link().is_symlink());
    Ok(())
}
