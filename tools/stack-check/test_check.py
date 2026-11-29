import json
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

CHECK = Path(__file__).with_name("check.py")
STACK = tomllib.loads(CHECK.with_name("stack.toml").read_text())
MORF = STACK["family"]["morf"]["revision"]
MOOSE = STACK["family"]["moose"]["revision"]


class StackCheck(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(dir=Path(__file__).parent)
        self.addCleanup(self.temp.cleanup)
        self.repo = Path(self.temp.name)
        (self.repo / "Cargo.toml").write_text(f'''[package]
name = "example"
version = "0.1.0"
[dependencies]
morf = {{ git = "https://github.com/Matari-Audio/MORF", rev = "{MORF}" }}
''')
        self.lock(f'''[[package]]
name = "morf"
version = "1.0.0"
source = "git+https://github.com/Matari-Audio/MORF?rev={MUI}#{MORF}"
''')

    def lock(self, content):
        (self.repo / "Cargo.lock").write_text('version = 4\n' + content)

    def run_check(self):
        result = subprocess.run([sys.executable, str(CHECK), str(self.repo)], text=True, capture_output=True)
        self.assertIn(result.returncode, (0, 1), result.stderr)
        return result.returncode, json.loads(result.stdout)["repositories"][0]

    def test_coherent_fixture_passes_and_does_not_mutate(self):
        before = {p.name: p.read_bytes() for p in self.repo.iterdir()}
        code, report = self.run_check()
        self.assertEqual(code, 0)
        self.assertEqual(report["issues"], [])
        self.assertEqual(report["resolved"][0]["package"], "morf")
        self.assertEqual(before, {p.name: p.read_bytes() for p in self.repo.iterdir()})

    def test_explicit_invalid_configuration_cannot_skip_shipping_graph(self):
        config = self.repo / 'configuration.json'
        for value in ({}, None, [], False, ''):
            config.write_text(json.dumps(value))
            result = subprocess.run(
                [sys.executable, str(CHECK), str(self.repo), '--configuration', str(config)],
                text=True, capture_output=True,
            )
            self.assertEqual(result.returncode, 2, (value, result.stdout, result.stderr))
            self.assertEqual(result.stdout, '')
            self.assertIn('stack-check:', result.stderr)

    def test_framework_workspace_packages_are_registered(self):
        self.lock(f'''[[package]]
name = "moose-au"
version = "7.0.0"
source = "git+https://github.com/Matari-Audio/moose?rev={MOOSE}#{MOOSE}"
[[package]]
name = "morf-baseview"
version = "0.4.0"
source = "git+https://github.com/Matari-Audio/MORF?rev={MUI}#{MORF}"
''')
        code, report = self.run_check()
        self.assertEqual(code, 0, report["issues"])

    def test_forks_sources_and_tool_revisions_fail(self):
        self.lock(f'''[[package]]
name = "kontra-native-host"
version = "0.1.0"
[[package]]
name = "moose-baseview"
version = "1.0.0"
source = "git+https://github.com/Matari-Audio/MORF?rev={MUI}#{MORF}"
[[package]]
name = "moose-baseview"
version = "1.0.0"
source = "git+https://github.com/Matari-Audio/moose?rev={MOOSE}#{MOOSE}"
''')
        with (self.repo / "Cargo.toml").open("a") as f:
            f.write('\n[patch."https://github.com/Matari-Audio/MORF"]\nmui = { path = "vendor/morf" }\n')
        workflows = self.repo / ".github" / "workflows"
        workflows.mkdir(parents=True)
        (workflows / "release.yml").write_text(f'''env:
  MOOSE_REV: {MOOSE}
jobs:
  build:
    steps:
      - run: cargo install --git https://github.com/Matari-Audio/moose --rev "$MOOSE_REV" cargo-moose
      - run: cargo install --git https://github.com/Matari-Audio/moose --rev {'a' * 40} cargo-moose
''')
        code, report = self.run_check()
        self.assertEqual(code, 1)
        kinds = [issue["kind"] for issue in report["issues"]]
        for kind in ("custom-alias", "unregistered-source", "multiple-sources", "local-patch", "tooling-drift"):
            self.assertIn(kind, kinds)
        self.assertEqual([t["revision"] for t in report["tooling"]], [MOOSE, 'a' * 40])
        self.assertEqual(len([i for i in report["issues"] if i["kind"] == "tooling-drift"]), 1)

    def test_unpinned_declaration_and_unknown_source_fail(self):
        (self.repo / "Cargo.toml").write_text('[dependencies]\nmui = { git = "https://github.com/Matari-Audio/MORF" }\n')
        self.lock('''[[package]]
name = "morf"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
''')
        code, report = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn("declaration-drift", [i["kind"] for i in report["issues"]])
        self.assertIn("unregistered-source", [i["kind"] for i in report["issues"]])

    def test_baseview_compatibility_lane_leaves_legacy_api_alone(self):
        revision = STACK['family']['baseview_compat']['revision']
        fixed = f'git+https://github.com/DerpcatMusic/baseview?rev={revision}#{revision}'
        template = '''[[package]]
name = "baseview"
version = "0.1.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
[[package]]
name = "baseview"
version = "{version}"
source = "{source}"
'''
        self.lock(template.format(version='0.3.2', source=fixed))
        code, report = self.run_check()
        self.assertEqual(code, 0, report['issues'])
        self.assertEqual([p['version'] for p in report['resolved']], ['0.3.2'])
        for version in ('0.3.2', '0.3.7'):
            self.lock(template.format(version=version, source='registry+https://github.com/rust-lang/crates.io-index'))
            self.assertIn('unregistered-source', [i['kind'] for i in self.run_check()[1]['issues']])
        self.lock(template.format(version='0.1.1', source=fixed))
        self.assertIn('unregistered-source', [i['kind'] for i in self.run_check()[1]['issues']])

    def test_api_lane_manifest_requires_major_minor_and_owned_package(self):
        import check
        path = self.repo / 'stack.toml'
        contract = CHECK.with_name('stack.toml').read_text()
        for replacement in ('api_lines = { baseview = "0.3.*" }', 'api_lines = { different = "0.3" }'):
            path.write_text(contract.replace('api_lines = { baseview = "0.3" }', replacement))
            with self.assertRaisesRegex(ValueError, 'API lines'):
                check.load_manifest(path)


if __name__ == "__main__":
    unittest.main()
