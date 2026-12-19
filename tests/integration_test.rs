// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]

use systemd_targets::parse_target_unit;

#[test]
fn parse_target_unit_extracts_wants() {
    // Arrange
    let unit = "[Unit]\nDescription=Sigma Multi-User\nWants=network.target\n";

    // Act
    let target = parse_target_unit("multi-user.target", unit);

    // Assert
    assert_eq!(target.name, "multi-user.target");
    assert!(!target.deps.is_empty());
}
