//! The container image catalog: every image builds and satisfies its content
//! probe, so a stale image is rebuilt instead of silently reused.

mod common;

/// Every catalog image builds and satisfies its content probe. A stale image
/// (one predating a Containerfile change) fails the probe and is rebuilt.
#[test]
fn test_container_images_match_their_containerfiles() {
    for image in [&common::OPKG, &common::APK, &common::AGENT] {
        assert!(
            common::images::ensure(image),
            "image '{}' is missing or stale after a rebuild attempt",
            image.name
        );
    }
}
