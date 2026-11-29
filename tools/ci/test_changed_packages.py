import unittest

from changed_packages import select

PACKAGES = {
    "morf-scene": ("crates/morf-scene", set()),
    "morf": ("crates/morf", {"morf-scene"}),
    "morf-headless": ("crates/morf-headless", {"morf"}),
    "morf-vello": ("crates/morf-vello", set()),
}


class Select(unittest.TestCase):
    def test_a_leaf_change_tests_only_that_package(self):
        self.assertEqual(select(["crates/morf-headless/src/cli.rs"], PACKAGES), ["morf-headless"])

    def test_a_change_pulls_in_every_dependent(self):
        self.assertEqual(select(["crates/morf-scene/src/lib.rs"], PACKAGES), ["morf", "morf-headless", "morf-scene"])

    def test_shared_files_mean_the_whole_workspace(self):
        for f in ("Cargo.lock", ".github/workflows/pr.yml", "vendor/vello_cpu/src/lib.rs", "tools/verify.sh"):
            self.assertIsNone(select([f], PACKAGES), f)

    def test_docs_and_media_touch_no_root_package(self):
        self.assertEqual(select(["docs/platform-notes.md", "media/morf-cut/src/lib.rs"], PACKAGES), [])

    def test_prose_in_shared_dirs_is_not_shared(self):
        self.assertEqual(select(["vendor/README.md", ".github/PULL_REQUEST_TEMPLATE.md"], PACKAGES), [])

    def test_a_crate_readme_still_tests_its_crate(self):
        self.assertEqual(select(["crates/morf-vello/README.md"], PACKAGES), ["morf-vello"])


if __name__ == "__main__":
    unittest.main()
