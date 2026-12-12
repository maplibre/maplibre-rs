import json
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "check-evidence-gate.py"


class EvidenceGateTests(unittest.TestCase):
    def test_gate_passes_and_emits_valid_jsonl(self):
        res = subprocess.run(
            [sys.executable, str(SCRIPT), "--format=jsonl", "--skip-dep-closures"],
            cwd=str(ROOT),
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        events = [json.loads(line) for line in res.stdout.splitlines() if line.strip()]
        codes = [e["code"] for e in events]
        self.assertIn("GATE_CHECK_PASSED", codes)
        self.assertEqual(codes[-1], "GATE_OK")
        self.assertGreaterEqual(events[-1]["passed"], 7)


if __name__ == "__main__":
    unittest.main()
