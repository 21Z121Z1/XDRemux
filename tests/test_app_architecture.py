from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[1]
CI_WORKFLOW = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")


class SwiftAppArchitectureTests(unittest.TestCase):
    def test_complete_native_product_targets_arm64_and_macos_27(self) -> None:
        package = (ROOT / "Package.swift").read_text(encoding="utf-8")
        self.assertRegex(package, r'\.macOS\("27\.0"\)')

    def test_legacy_macos_gui_app_is_removed(self) -> None:
        self.assertFalse((ROOT / "apps" / "macos" / "XDRemuxApp").exists())

    def test_ci_runs_architecture_checks(self) -> None:
        plan = (ROOT / "scripts/ci/product-plan.json").read_text()
        self.assertIn("tests.test_app_architecture", plan)
        self.assertIn('scripts/ci/$PLAN-plan.json', CI_WORKFLOW)
        self.assertIn("actions/upload-artifact@v7", CI_WORKFLOW)


if __name__ == "__main__":
    unittest.main()
