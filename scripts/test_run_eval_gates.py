#!/usr/bin/env python3
"""Stdlib unittest suite for scripts/run_eval_gates.py."""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))

import run_eval_gates as gate  # noqa: E402

REPO_ROOT = SCRIPT_DIR.parent
LOGIC_JS = REPO_ROOT / "rust" / "crates" / "ui" / "src" / "pack3_logic.js"
RUNNER = SCRIPT_DIR / "run_eval_gates.py"
SAMPLE_SUITE = SCRIPT_DIR / "fixtures" / "eval_suite_sample.json"
SAMPLE_FIXTURE = SCRIPT_DIR / "fixtures" / "eval_fixture.json"


class ScoringParityTests(unittest.TestCase):
    def test_tokenize_and_token_f1(self):
        self.assertEqual(
            gate.tokenize_words("Hello, World! 42_x"), ["hello", "world", "42", "x"]
        )
        self.assertEqual(gate.tokenize_words(None), [])
        f1 = gate.token_f1("the cat sat", "the dog sat")
        self.assertAlmostEqual(f1, 2.0 / 3.0, places=12)

    def test_empty_criteria(self):
        r1 = gate.score_eval_answer("hello", {})
        self.assertEqual((r1["score"], r1["passed"]), (1, True))
        r2 = gate.score_eval_answer("   ", {})
        self.assertEqual((r2["score"], r2["passed"]), (0, False))

    def test_must_include_case_and_missing_required(self):
        c = {"mustInclude": ["42", "BLUE"]}
        ok = gate.score_eval_answer("the answer is 42 and it is Blue", c)
        self.assertEqual(ok["score"], 1)
        self.assertTrue(ok["passed"])

        # Missing mustInclude fails even when score >= 0.6 thanks to reference weight.
        mixed = gate.score_eval_answer(
            "a b c d",
            {"mustInclude": ["a", "zzz"], "reference": "a b c d"},
        )
        self.assertEqual(mixed["score"], 0.75)
        self.assertFalse(mixed["passed"])

    def test_keywords_coverage_does_not_set_missing_required(self):
        c = {"keywords": ["alpha", "beta", "gamma"]}
        two_of_three = gate.score_eval_answer("alpha beta", c)
        self.assertEqual(two_of_three["score"], 0.667)
        self.assertTrue(two_of_three["passed"])

        one_of_two = gate.score_eval_answer("alpha", {"keywords": ["alpha", "beta"]})
        self.assertEqual(one_of_two["score"], 0.5)
        self.assertFalse(one_of_two["passed"])

    def test_must_exclude_violation_fails_despite_score_above_threshold(self):
        c = {"mustInclude": ["solution"], "mustExclude": ["badword"]}
        r = gate.score_eval_answer("solution with badword inside", c)
        self.assertEqual(r["score"], 0.75)
        self.assertFalse(r["passed"])

    def test_reference_f1_threshold(self):
        exact = gate.score_eval_answer(
            "alpha beta gamma", {"reference": "alpha beta gamma"}
        )
        self.assertEqual(exact["score"], 1)
        self.assertTrue(exact["passed"])

        # Score rounds to 0.611 (>= 0.6) but reference F1 is 0.2222 < 0.5 -> fails.
        low_f1 = gate.score_eval_answer(
            "a b c d", {"mustInclude": ["a"], "reference": "a x y z w"}
        )
        self.assertEqual(low_f1["score"], 0.611)
        self.assertFalse(low_f1["passed"])

    def test_js_math_round_half_up_parity(self):
        # 1/16 coverage = 0.0625; JS Math.round(62.5) = 63 -> 0.063 (banker's round gives 0.062).
        c = {"keywords": ["hit"] + [f"miss{i}" for i in range(15)]}
        r = gate.score_eval_answer("only hit here", c)
        self.assertEqual(r["score"], 0.063)

    def test_string_criteria_and_extension_checks(self):
        # Single string mustInclude is accepted like JS listOfStrings.
        s = gate.score_eval_answer("value is 7", {"mustInclude": "7"})
        self.assertTrue(s["passed"])

        exact_ok = gate.score_eval_answer(
            "  Paris \n", {"check": "exact", "expected": "Paris"}
        )
        self.assertEqual((exact_ok["score"], exact_ok["passed"]), (1, True))
        exact_bad = gate.score_eval_answer(
            "London", {"check": "exact", "expected": "Paris"}
        )
        self.assertEqual((exact_bad["score"], exact_bad["passed"]), (0, False))

        rx_ok = gate.score_eval_answer(
            "id=abc-991 end", {"check": "regex", "pattern": r"abc-\d+"}
        )
        self.assertTrue(rx_ok["passed"])
        rx_bad = gate.score_eval_answer("anything", {"check": "regex", "pattern": "["})
        self.assertFalse(rx_bad["passed"])
        self.assertIn("invalid regex", rx_bad["details"])

        schema = {
            "type": "object",
            "required": ["ok", "count"],
            "additionalProperties": False,
            "properties": {
                "ok": {"type": "boolean"},
                "count": {"type": "integer"},
            },
        }
        fenced = '```json\n{"ok": true, "count": 3}\n```'
        js = gate.score_eval_answer(fenced, {"check": "json_schema", "schema": schema})
        self.assertTrue(js["passed"], js["details"])
        self.assertEqual(js["score"], 1)

        extra = gate.score_eval_answer(
            '{"ok": true, "count": 3, "extra": 1}',
            {"check": "json_schema", "schema": schema},
        )
        self.assertFalse(extra["passed"])
        bool_as_int = gate.score_eval_answer(
            '{"ok": true, "count": true}', {"check": "json_schema", "schema": schema}
        )
        self.assertFalse(bool_as_int["passed"])
        bad_json = gate.score_eval_answer(
            "not json at all", {"check": "json_schema", "schema": schema}
        )
        self.assertFalse(bad_json["passed"])

        arr_ok = gate.validate_json_value(
            ["a", "b"],
            {
                "type": "array",
                "minItems": 2,
                "maxItems": 3,
                "items": {"type": "string"},
            },
        )
        self.assertEqual(arr_ok[0], True)
        enum_ok = gate.validate_json_value(True, {"enum": [1, True]})
        self.assertEqual(enum_ok[0], True)
        enum_bad = gate.validate_json_value(1, {"enum": [True]})
        self.assertEqual(enum_bad[0], False)

    @unittest.skipIf(shutil.which("node") is None, "node not available")
    def test_cross_language_node_parity(self):
        cases = [
            {"answer": "hello world", "criteria": {}},
            {"answer": "", "criteria": {}},
            {
                "answer": "The value is 42 and color is blue",
                "criteria": {"mustInclude": ["42", "blue"], "keywords": ["value"]},
            },
            {
                "answer": "only alpha present",
                "criteria": {"keywords": ["alpha", "beta", "gamma"]},
            },
            {
                "answer": "solution with forbidden",
                "criteria": {"mustInclude": ["solution"], "mustExclude": ["forbidden"]},
            },
            {
                "answer": "a b c d",
                "criteria": {"mustInclude": ["a"], "reference": "a x y z w"},
            },
            {
                "answer": "the cat sat on the mat",
                "criteria": {
                    "reference": "the cat sat on a mat",
                    "mustInclude": ["cat"],
                },
            },
            {
                "answer": "x " * 3,
                "criteria": {"keywords": ["hit"] + [f"miss{i}" for i in range(15)]},
            },
        ]
        node_script = (
            "import { pathToFileURL } from 'node:url';\n"
            "const m = await import(pathToFileURL(process.argv[1]).href);\n"
            "const cases = JSON.parse(process.argv[2]);\n"
            "const out = cases.map((c) => m.scoreEvalAnswer(c.answer, c.criteria));\n"
            "process.stdout.write(JSON.stringify(out));\n"
        )
        proc = subprocess.run(
            [
                "node",
                "--input-type=module",
                "-e",
                node_script,
                str(LOGIC_JS),
                json.dumps(cases),
            ],
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        js_results = json.loads(proc.stdout)
        self.assertEqual(len(js_results), len(cases))
        for case, js_r in zip(cases, js_results):
            py_r = gate.score_eval_answer(case["answer"], case["criteria"])
            self.assertAlmostEqual(py_r["score"], js_r["score"], delta=1e-9, msg=case)
            self.assertEqual(py_r["passed"], js_r["passed"], msg=case)


class OfflineAndGateTests(unittest.TestCase):
    def test_offline_cli_main_success_and_report(self):
        with tempfile.TemporaryDirectory() as td:
            out = Path(td) / "nested" / "report.json"
            rc = gate.main(
                [
                    "--suite-file",
                    str(SAMPLE_SUITE),
                    "--offline-fixture",
                    str(SAMPLE_FIXTURE),
                    "--min-pass-rate",
                    "1.0",
                    "--max-regressions",
                    "0",
                    "--output",
                    str(out),
                ]
            )
            self.assertEqual(rc, 0)
            report = json.loads(out.read_text(encoding="utf-8"))
            self.assertEqual(report["total"], 3)
            self.assertEqual(report["passed"], 3)
            self.assertEqual(report["passRate"], 100.0)
            self.assertTrue(report["summary"]["gatePass"])
            for r in report["results"]:
                self.assertIn("prompt", r)
                self.assertIn("score", r)
                self.assertIn("passed", r)

    def test_min_pass_rate_boundary_and_percentage_syntax(self):
        suite = {
            "name": "five",
            "items": [{"prompt": f"p{i}", "mustInclude": [str(i)]} for i in range(5)],
        }
        with tempfile.TemporaryDirectory() as td:
            sf = Path(td) / "s.json"
            sf.write_text(json.dumps(suite), encoding="utf-8")
            fix = Path(td) / "f.json"
            # 4 of 5 correct -> 0.8 fraction.
            fix.write_text(
                json.dumps({"p0": "0", "p1": "1", "p2": "2", "p3": "3", "p4": "wrong"}),
                encoding="utf-8",
            )

            self.assertEqual(
                gate.main(
                    [
                        "--suite-file",
                        str(sf),
                        "--offline-fixture",
                        str(fix),
                        "--min-pass-rate",
                        "0.8",
                    ]
                ),
                0,
            )
            self.assertEqual(
                gate.main(
                    [
                        "--suite-file",
                        str(sf),
                        "--offline-fixture",
                        str(fix),
                        "--min-pass-rate",
                        "80",
                    ]
                ),
                0,
            )
            self.assertEqual(
                gate.main(
                    [
                        "--suite-file",
                        str(sf),
                        "--offline-fixture",
                        str(fix),
                        "--min-pass-rate",
                        "0.81",
                    ]
                ),
                1,
            )

    def test_missing_fixture_answer_fails_cleanly(self):
        with tempfile.TemporaryDirectory() as td:
            out = Path(td) / "r.json"
            rc = gate.main(
                [
                    "--suite-file",
                    str(SAMPLE_SUITE),
                    "--offline-fixture",
                    str(SAMPLE_FIXTURE),
                    "--min-pass-rate",
                    "0.8",
                    "--output",
                    str(out),
                ]
            )
            self.assertEqual(rc, 0)
            partial = {"What is 12 * 13?": "156"}
            pf = Path(td) / "partial.json"
            pf.write_text(json.dumps(partial), encoding="utf-8")
            rc2 = gate.main(
                [
                    "--suite-file",
                    str(SAMPLE_SUITE),
                    "--offline-fixture",
                    str(pf),
                    "--output",
                    str(out),
                ]
            )
            self.assertEqual(rc2, 1)
            rep = json.loads(out.read_text(encoding="utf-8"))
            missing = [
                r for r in rep["results"] if "missing fixture answer" in r["details"]
            ]
            self.assertEqual(len(missing), 2)
            self.assertTrue(all(not r["passed"] and not r["ok"] for r in missing))

    def test_baseline_regressions_and_independence_from_pass_threshold(self):
        with tempfile.TemporaryDirectory() as td:
            td_p = Path(td)
            base_report = td_p / "base.json"
            self.assertEqual(
                gate.main(
                    [
                        "--suite-file",
                        str(SAMPLE_SUITE),
                        "--offline-fixture",
                        str(SAMPLE_FIXTURE),
                        "--output",
                        str(base_report),
                    ]
                ),
                0,
            )
            # Break only prompt 1; min pass rate 0.0 would pass without regression gate.
            bad_fixture = td_p / "bad.json"
            bad_fixture.write_text(
                json.dumps(
                    {
                        "What is 12 * 13?": "totally wrong",
                        "Capital of France?": "Paris",
                        "JSON status": '{"ok": true}',
                    }
                ),
                encoding="utf-8",
            )
            out = td_p / "after.json"
            rc = gate.main(
                [
                    "--suite-file",
                    str(SAMPLE_SUITE),
                    "--offline-fixture",
                    str(bad_fixture),
                    "--min-pass-rate",
                    "0.0",
                    "--max-regressions",
                    "0",
                    "--baseline",
                    str(base_report),
                    "--output",
                    str(out),
                ]
            )
            self.assertEqual(rc, 1)
            rep = json.loads(out.read_text(encoding="utf-8"))
            self.assertFalse(rep["summary"]["gatePass"])
            self.assertEqual(rep["summary"]["regressions"], 1)
            self.assertEqual(rep["summary"]["regressedPrompts"], ["What is 12 * 13?"])

            # Allowing 1 regression passes the gate.
            self.assertEqual(
                gate.main(
                    [
                        "--suite-file",
                        str(SAMPLE_SUITE),
                        "--offline-fixture",
                        str(bad_fixture),
                        "--min-pass-rate",
                        "0.0",
                        "--max-regressions",
                        "1",
                        "--baseline",
                        str(base_report),
                    ]
                ),
                0,
            )

            # Regression ignores items that failed before and after or newly passed.
            baseline_mod = json.loads(base_report.read_text(encoding="utf-8"))
            for row in baseline_mod["results"]:
                if row["prompt"] == "Capital of France?":
                    row["passed"] = False
                    row["score"] = 0.0
            base_mod_path = td_p / "base_mod.json"
            base_mod_path.write_text(json.dumps(baseline_mod), encoding="utf-8")
            rc_new_pass = gate.main(
                [
                    "--suite-file",
                    str(SAMPLE_SUITE),
                    "--offline-fixture",
                    str(SAMPLE_FIXTURE),
                    "--min-pass-rate",
                    "1.0",
                    "--max-regressions",
                    "0",
                    "--baseline",
                    str(base_mod_path),
                ]
            )
            self.assertEqual(rc_new_pass, 0)

    def test_config_errors_exit_2(self):
        with tempfile.TemporaryDirectory() as td:
            td_p = Path(td)
            bad_suite = td_p / "bad.json"
            bad_suite.write_text('{"name": "empty", "items": []}', encoding="utf-8")
            self.assertEqual(
                gate.main(
                    [
                        "--suite-file",
                        str(bad_suite),
                        "--offline-fixture",
                        str(SAMPLE_FIXTURE),
                    ]
                ),
                2,
            )

            bad_json = td_p / "broken.json"
            bad_json.write_text("{not json", encoding="utf-8")
            self.assertEqual(
                gate.main(
                    [
                        "--suite-file",
                        str(bad_json),
                        "--offline-fixture",
                        str(SAMPLE_FIXTURE),
                    ]
                ),
                2,
            )

            bad_prompt = td_p / "badp.json"
            bad_prompt.write_text('[{"mustInclude": ["x"]}]', encoding="utf-8")
            self.assertEqual(gate.main(["--suite-file", str(bad_prompt)]), 2)

            self.assertEqual(
                gate.main(
                    [
                        "--suite-file",
                        str(SAMPLE_SUITE),
                        "--offline-fixture",
                        str(SAMPLE_FIXTURE),
                        "--baseline",
                        str(td_p / "missing-baseline.json"),
                    ]
                ),
                2,
            )

            self.assertEqual(gate.main(["--offline-fixture", str(SAMPLE_FIXTURE)]), 2)

    def test_suite_file_shapes(self):
        with tempfile.TemporaryDirectory() as td:
            p1 = Path(td) / "items.json"
            p1.write_text(
                '[{"prompt": "a", "mustInclude": ["x"]}, {"prompt": "b"}]',
                encoding="utf-8",
            )
            suites1 = gate.load_suite_file(str(p1))
            self.assertEqual(len(suites1), 1)
            self.assertEqual(suites1[0]["name"], "items")
            self.assertEqual(len(suites1[0]["items"]), 2)

            p2 = Path(td) / "multi.json"
            p2.write_text(
                json.dumps(
                    [
                        {"name": "A", "items": [{"prompt": "p1"}]},
                        {"name": "B", "items": [{"prompt": "p2"}]},
                    ]
                ),
                encoding="utf-8",
            )
            suites2 = gate.load_suite_file(str(p2))
            self.assertEqual([s["name"] for s in suites2], ["A", "B"])

    def test_subprocess_cli_exit_codes(self):
        ok = subprocess.run(
            [
                sys.executable,
                str(RUNNER),
                "--suite-file",
                str(SAMPLE_SUITE),
                "--offline-fixture",
                str(SAMPLE_FIXTURE),
                "--min-pass-rate",
                "1.0",
            ],
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        self.assertEqual(ok.returncode, 0, ok.stderr)
        self.assertIn("PASS gate:", ok.stdout)

        bad = subprocess.run(
            [
                sys.executable,
                str(RUNNER),
                "--suite-file",
                str(SAMPLE_SUITE),
                "--offline-fixture",
                str(SAMPLE_FIXTURE),
                "--min-pass-rate",
                "not-a-number",
            ],
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        self.assertEqual(bad.returncode, 2)


class _FakeApiHandler(BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        pass

    def _send_json(self, status: int, obj) -> None:
        body = json.dumps(obj).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/api/v1/kv/eval_suite":
            auth = self.headers.get("Authorization", "")
            self.server.seen_get_auth.append(auth)
            if auth != "Bearer secret-token":
                self._send_json(401, {"error": "unauthorized"})
                return
            self._send_json(
                200,
                {
                    "items": [
                        {
                            "value": {
                                "id": "kv-1",
                                "name": "KV Math",
                                "model": "kv-model",
                                "items": [{"prompt": "2+2?", "mustInclude": ["4"]}],
                            }
                        },
                        {
                            "id": "kv-2",
                            "name": "KV Direct",
                            "items": [{"prompt": "2+2?", "mustInclude": ["4"]}],
                        },
                    ]
                },
            )
            return
        self._send_json(404, {"error": "not found"})

    def do_POST(self):
        if self.path != "/openai/v1/chat/completions":
            self._send_json(404, {"error": "not found"})
            return
        length = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(length).decode("utf-8"))
        prompt = body["messages"][0]["content"]
        self.server.seen_posts.append(
            {
                "auth": self.headers.get("Authorization", ""),
                "model": body.get("model"),
                "temperature": body.get("temperature"),
                "max_tokens": body.get("max_tokens"),
                "stream": body.get("stream"),
                "prompt": prompt,
            }
        )
        if prompt == "TRIGGER_500":
            self._send_json(500, {"error": {"message": "boom"}})
            return
        answers = {
            "What is 2+2?": "4",
            "2+2?": "4",
            "Capital of France?": "Paris",
        }
        ans = answers.get(prompt, "unknown")
        self._send_json(
            200,
            {
                "choices": [
                    {"index": 0, "message": {"role": "assistant", "content": ans}}
                ]
            },
        )


class LiveHttpTests(unittest.TestCase):
    def setUp(self):
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), _FakeApiHandler)
        self.server.seen_posts = []
        self.server.seen_get_auth = []
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.base_url = f"http://127.0.0.1:{self.server.server_address[1]}"

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)

    def test_live_chat_completions_and_http_500_isolation(self):
        with tempfile.TemporaryDirectory() as td:
            sf = Path(td) / "live.json"
            sf.write_text(
                json.dumps(
                    {
                        "name": "Live Suite",
                        "items": [
                            {"prompt": "What is 2+2?", "mustInclude": ["4"]},
                            {"prompt": "TRIGGER_500", "mustInclude": ["4"]},
                            {"prompt": "Capital of France?", "mustInclude": ["Paris"]},
                        ],
                    }
                ),
                encoding="utf-8",
            )
            out = Path(td) / "live-report.json"
            rc = gate.main(
                [
                    "--suite-file",
                    str(sf),
                    "--api-base",
                    self.base_url,
                    "--api-key",
                    "secret-token",
                    "--model",
                    "live-model",
                    "--min-pass-rate",
                    "1.0",
                    "--output",
                    str(out),
                ]
            )
            self.assertEqual(rc, 1)
            report = json.loads(out.read_text(encoding="utf-8"))
            self.assertEqual(report["total"], 3)
            self.assertEqual(report["passed"], 2)
            self.assertFalse(report["results"][1]["ok"])
            self.assertFalse(report["results"][1]["passed"])
            self.assertEqual(report["results"][1]["score"], 0)
            self.assertTrue(
                any("HTTP 500" in d for d in report["results"][1]["details"])
            )
            self.assertEqual(report["httpStatusCounts"].get("500"), 1)
            self.assertEqual(report["results"][0]["score"], 1)

            chat_posts = self.server.seen_posts
            self.assertEqual(len(chat_posts), 3)
            self.assertTrue(all(p["auth"] == "Bearer secret-token" for p in chat_posts))
            self.assertTrue(
                all(
                    p["temperature"] == 0.2
                    and p["max_tokens"] == 2048
                    and p["stream"] is False
                    for p in chat_posts
                )
            )
            self.assertTrue(all(p["model"] == "live-model" for p in chat_posts))

            # With lower pass threshold the other items still pass the gate.
            self.assertEqual(
                gate.main(
                    [
                        "--suite-file",
                        str(sf),
                        "--api-base",
                        self.base_url,
                        "--api-key",
                        "secret-token",
                        "--model",
                        "live-model",
                        "--min-pass-rate",
                        "0.5",
                    ]
                ),
                0,
            )

    def test_live_from_kv_unwraps_value_and_direct_items(self):
        with tempfile.TemporaryDirectory() as td:
            out = Path(td) / "kv-report.json"
            rc = gate.main(
                [
                    "--from-kv",
                    "--api-base",
                    self.base_url,
                    "--api-key",
                    "secret-token",
                    "--model",
                    "kv-test-model",
                    "--min-pass-rate",
                    "1.0",
                    "--output",
                    str(out),
                ]
            )
            self.assertEqual(rc, 0)
            report = json.loads(out.read_text(encoding="utf-8"))
            self.assertEqual(len(report["suites"]), 2)
            self.assertEqual(report["total"], 2)
            self.assertEqual(report["passed"], 2)
            self.assertEqual(self.server.seen_get_auth[0], "Bearer secret-token")

    def test_from_kv_bad_key_is_config_error_exit_2(self):
        rc = gate.main(
            [
                "--from-kv",
                "--api-base",
                self.base_url,
                "--api-key",
                "wrong-key",
                "--model",
                "m",
            ]
        )
        self.assertEqual(rc, 2)

    def test_live_missing_model_is_config_error_exit_2(self):
        with tempfile.TemporaryDirectory() as td:
            sf = Path(td) / "nomodel.json"
            sf.write_text('[{"prompt": "hi", "mustInclude": ["h"]}]', encoding="utf-8")
            rc = gate.main(
                [
                    "--suite-file",
                    str(sf),
                    "--api-base",
                    self.base_url,
                    "--api-key",
                    "secret-token",
                    "--model",
                    "",
                ]
            )
            self.assertEqual(rc, 2)


if __name__ == "__main__":
    unittest.main(verbosity=2)
