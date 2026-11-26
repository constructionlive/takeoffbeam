//! Where Takeoff Desk keeps its settings, price book and chats.

use std::path::{Path, PathBuf};

/// `<platform config dir>/Takeoff Desk` (pass `dirs::config_dir()`), with two
/// exceptions so tests never touch the person's real files:
/// - `$TAKEOFF_CONFIG_DIR` set: that folder.
/// - running as a cargo test binary (`target/<profile>/deps/…`): a
///   per-process folder in the temp dir.
pub fn config_dir(platform: Option<PathBuf>) -> PathBuf {
	if let Some(d) = std::env::var_os("TAKEOFF_CONFIG_DIR").filter(|d| !d.is_empty()) {
		return PathBuf::from(d);
	}
	if std::env::current_exe().is_ok_and(|exe| is_test_binary(&exe)) {
		return std::env::temp_dir().join(format!("takeoff-test-config-{}", std::process::id()));
	}
	platform.unwrap_or_else(std::env::temp_dir).join("Takeoff Desk")
}

/// Cargo puts test, bench and doctest binaries in `target/<profile>/deps`;
/// `cargo run` and packaged apps run from elsewhere.
fn is_test_binary(exe: &Path) -> bool {
	exe.parent().and_then(Path::file_name).is_some_and(|n| n == "deps")
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn tests_never_use_the_real_config_dir() {
		let real = PathBuf::from("/real/config");
		assert!(!config_dir(Some(real.clone())).starts_with(&real));
		assert!(is_test_binary(Path::new("/x/target/debug/deps/interaction-0123abcd")));
		assert!(!is_test_binary(Path::new("/x/target/debug/takeoff-desk")));
		assert!(!is_test_binary(Path::new("/Applications/Takeoff Desk.app/Contents/MacOS/takeoff-desk")));
	}
}
