#!/usr/bin/env python3
"""Stdlib-only evaluation gate runner with WebUI scoreEvalAnswer parity.

Exit codes:
  0  gate passed
  1  gate failed (pass-rate threshold or baseline regressions)
  2  invalid arguments, unreadable/invalid suite or baseline files, KV load failure
"""

from __future__ import annotations

import argparse
import concurrent.futures
import datetime as dt
import json
import math
import os
import re
import sys
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

MAX_TEXT_CHARS = 2000


def _js_str(value) -> str:
    if value is None:
        return "null"
    if value is True:
        return "true"
    if value is False:
        return "false"
    return str(value)


def _js_round(value: float) -> int:
    return math.floor(value + 0.5)


def _round3(value: float) -> float:
    return _js_round(value * 1000.0) / 1000.0


def _round1(value: float) -> float:
    return _js_round(value * 10.0) / 10.0


def tokenize_words(text) -> list[str]:
    s = "" if text is None else str(text)
    return re.findall(r"[a-z0-9]+", s.lower())


def token_f1(a, b) -> float:
    ta = tokenize_words(a)
    tb = tokenize_words(b)
    if not ta or not tb:
        return 0.0
    counts_b: dict[str, int] = {}
    for w in tb:
        counts_b[w] = counts_b.get(w, 0) + 1
    overlap = 0
    for w in ta:
        c = counts_b.get(w, 0)
        if c > 0:
            overlap += 1
            counts_b[w] = c - 1
    p = overlap / len(ta)
    r = overlap / len(tb)
    return (2 * p * r) / (p + r) if (p + r) > 0 else 0.0


def _list_of_strings(v) -> list[str]:
    if isinstance(v, list):
        arr = v
    elif isinstance(v, str) and v.strip():
        arr = [v]
    else:
        arr = []
    return [s for s in (_js_str(x) for x in arr) if s.strip()]


def _score_webui(ans: str, criteria: dict) -> dict:
    lower = ans.lower()
    c = criteria if isinstance(criteria, dict) else {}
    must_include = _list_of_strings(c.get("mustInclude"))
    must_exclude = _list_of_strings(c.get("mustExclude"))
    keywords = _list_of_strings(c.get("keywords"))
    ref_raw = c.get("reference")
    reference = ref_raw if isinstance(ref_raw, str) and ref_raw.strip() else ""
    details: list[str] = []

    if not must_include and not must_exclude and not keywords and not reference:
        non_empty = len(ans.strip()) > 0
        return {
            "score": 1 if non_empty else 0,
            "passed": non_empty,
            "details": [
                "Non-empty answer (no criteria supplied)"
                if non_empty
                else "Empty answer with no criteria supplied"
            ],
        }

    weighted_sum = 0.0
    weight_total = 0.0
    missing_required = False

    if must_include:
        missing = [s for s in must_include if s.lower() not in lower]
        coverage = (len(must_include) - len(missing)) / len(must_include)
        weighted_sum += 2 * coverage
        weight_total += 2
        if missing:
            missing_required = True
            details.append("Missing required phrases: " + ", ".join(missing))
        else:
            details.append("All mustInclude phrases found")

    if keywords:
        missing = [s for s in keywords if s.lower() not in lower]
        coverage = (len(keywords) - len(missing)) / len(keywords)
        weighted_sum += coverage
        weight_total += 1
        details.append("Keyword coverage " + str(_js_round(coverage * 100)) + "%")

    f1 = 0.0
    if reference:
        f1 = token_f1(ans, reference)
        weighted_sum += 2 * f1
        weight_total += 2
        details.append("Reference F1 " + str(_round2_for_detail(f1)))

    violations = 0
    for bad in must_exclude:
        if bad.lower() in lower:
            violations += 1
            details.append("Forbidden phrase found: " + bad)

    score = weighted_sum / weight_total if weight_total > 0 else 1.0
    score = max(0.0, min(1.0, score - violations * 0.25))
    score = _js_round(score * 1000.0) / 1000.0
    ref_ok = not reference or f1 >= 0.5
    passed = (not missing_required) and violations == 0 and ref_ok and score >= 0.6
    if reference and f1 < 0.5:
        details.append("Reference F1 below 0.5 pass threshold")
    if score < 0.6:
        details.append("Score below 0.6 pass threshold")
    return {"score": score, "passed": passed, "details": details}


def _round2_for_detail(v: float):
    n = _js_round(v * 100.0) / 100.0
    return int(n) if n == int(n) else n


def strip_json_fences(text: str) -> str:
    s = text.strip()
    if s.startswith("```"):
        s = re.sub(r"^```[^\r\n`]*\r?\n?", "", s, count=1)
    if s.endswith("```"):
        s = s[:-3].strip()
    return s.strip()


def _json_type_matches(value, type_name: str) -> bool:
    if type_name == "object":
        return isinstance(value, dict)
    if type_name == "array":
        return isinstance(value, list)
    if type_name == "string":
        return isinstance(value, str)
    if type_name == "number":
        return (
            isinstance(value, (int, float))
            and not isinstance(value, bool)
            and math.isfinite(value)
        )
    if type_name == "integer":
        return (isinstance(value, int) and not isinstance(value, bool)) or (
            isinstance(value, float) and math.isfinite(value) and value.is_integer()
        )
    if type_name == "boolean":
        return isinstance(value, bool)
    if type_name == "null":
        return value is None
    return False


def _enum_equal(a, b) -> bool:
    if isinstance(a, bool) != isinstance(b, bool):
        return False
    if isinstance(a, (int, float)) and isinstance(b, (int, float)):
        return a == b
    return a == b and isinstance(a, type(b))


def validate_json_value(value, schema) -> tuple[bool, str]:
    if not isinstance(schema, dict):
        return True, ""

    stype = schema.get("type")
    if stype is not None:
        types = stype if isinstance(stype, list) else [stype]
        if not any(isinstance(t, str) and _json_type_matches(value, t) for t in types):
            return False, "type mismatch: expected " + str(stype)

    if "enum" in schema:
        opts = schema["enum"]
        if not isinstance(opts, list) or not any(_enum_equal(value, o) for o in opts):
            return False, "value not in enum"

    if isinstance(value, dict):
        required = schema.get("required")
        if isinstance(required, list):
            for req in required:
                if req not in value:
                    return False, "missing required property '" + str(req) + "'"
        props = schema.get("properties")
        if isinstance(props, dict):
            for key, subschema in props.items():
                if key in value:
                    ok, msg = validate_json_value(value[key], subschema)
                    if not ok:
                        return False, f"{key}: {msg}"
        if schema.get("additionalProperties") is False and isinstance(props, dict):
            for key in value:
                if key not in props:
                    return False, "additional property '" + str(key) + "' not allowed"

    if isinstance(value, list):
        min_items = schema.get("minItems")
        if isinstance(min_items, int) and len(value) < min_items:
            return False, f"expected at least {min_items} items"
        max_items = schema.get("maxItems")
        if isinstance(max_items, int) and len(value) > max_items:
            return False, f"expected at most {max_items} items"
        items_schema = schema.get("items")
        if isinstance(items_schema, dict):
            for idx, elem in enumerate(value):
                ok, msg = validate_json_value(elem, items_schema)
                if not ok:
                    return False, f"[{idx}] {msg}"

    return True, ""


def _run_extension_check(ans: str, item: dict) -> dict:
    check = item.get("check")
    if check == "exact":
        expected = _js_str(item.get("expected", ""))
        ok = ans.strip() == expected.strip()
        return {
            "score": 1 if ok else 0,
            "passed": ok,
            "details": ["Exact match OK" if ok else "Exact match failed"],
        }
    if check == "regex":
        pattern = _js_str(item.get("pattern", ""))
        try:
            ok = re.search(pattern, ans, re.S) is not None
        except re.error:
            return {"score": 0, "passed": False, "details": ["invalid regex"]}
        return {
            "score": 1 if ok else 0,
            "passed": ok,
            "details": ["Regex matched" if ok else "Regex did not match"],
        }
    if check == "json_schema":
        cleaned = strip_json_fences(ans)
        candidate = cleaned
        try:
            val = json.loads(candidate)
        except json.JSONDecodeError:
            start = cleaned.find("{")
            end = cleaned.rfind("}")
            if start >= 0 and end > start:
                try:
                    val = json.loads(cleaned[start : end + 1])
                except json.JSONDecodeError as exc:
                    return {
                        "score": 0,
                        "passed": False,
                        "details": ["invalid JSON: " + exc.msg],
                    }
            else:
                return {
                    "score": 0,
                    "passed": False,
                    "details": ["invalid JSON in answer"],
                }
        ok, msg = validate_json_value(val, item.get("schema", {}))
        return {
            "score": 1 if ok else 0,
            "passed": ok,
            "details": ["JSON schema OK" if ok else msg],
        }
    raise ValueError(f"unsupported check type: {check}")


def score_eval_answer(answer, criteria: dict) -> dict:
    ans = (
        ""
        if answer is None
        else (_js_str(answer) if isinstance(answer, bool) else str(answer))
    )
    c = criteria if isinstance(criteria, dict) else {}
    check = c.get("check")
    if check in ("exact", "regex", "json_schema"):
        return _run_extension_check(ans, c)
    return _score_webui(ans, c)


def _validate_suite(raw, default_name: str) -> dict:
    if not isinstance(raw, dict):
        raise ValueError(f"suite '{default_name}' must be a JSON object")
    items = raw.get("items")
    if not isinstance(items, list) or not items:
        raise ValueError(f"suite '{default_name}' must contain a non-empty items array")
    for idx, item in enumerate(items):
        if (
            not isinstance(item, dict)
            or not isinstance(item.get("prompt"), str)
            or not item["prompt"].strip()
        ):
            raise ValueError(
                f"suite '{default_name}' item {idx + 1} must have a non-empty string prompt"
            )
    model = raw.get("model")
    return {
        "name": str(raw.get("name") or default_name),
        "model": str(model) if isinstance(model, str) and model else None,
        "items": items,
    }


def load_suite_file(path: str) -> list[dict]:
    with open(path, "r", encoding="utf-8") as fh:
        try:
            data = json.load(fh)
        except json.JSONDecodeError as exc:
            raise ValueError(f"invalid JSON in suite file {path}: {exc.msg}") from exc
    stem = Path(path).stem
    if isinstance(data, dict):
        return [_validate_suite(data, stem)]
    if isinstance(data, list):
        if not data:
            raise ValueError(f"suite file {path} is an empty list")
        if all(isinstance(x, dict) and "items" in x for x in data):
            return [
                _validate_suite(s, f"{stem}-{idx + 1}") for idx, s in enumerate(data)
            ]
        if all(isinstance(x, dict) and "prompt" in x for x in data):
            return [_validate_suite({"name": stem, "items": data}, stem)]
        raise ValueError(
            f"suite file {path} mixes suites and items or has unknown shape"
        )
    raise ValueError(
        f"suite file {path} must contain a suite object, item list, or suite list"
    )


def _unwrap_kv_suite(entry, idx: int) -> list[dict]:
    candidate = entry.get("value", entry) if isinstance(entry, dict) else entry
    if (
        isinstance(candidate, dict)
        and "items" not in candidate
        and isinstance(candidate.get("data"), (dict, list))
    ):
        candidate = candidate["data"]
    if isinstance(candidate, list):
        if not candidate:
            return []
        if all(isinstance(x, dict) and "items" in x for x in candidate):
            return [
                _validate_suite(s, f"kv-suite-{idx}-{j}")
                for j, s in enumerate(candidate)
            ]
        name = (
            entry.get("name")
            if isinstance(entry, dict) and isinstance(entry.get("name"), str)
            else f"kv-suite-{idx + 1}"
        )
        return [_validate_suite({"name": name, "items": candidate}, name)]
    if isinstance(candidate, dict) and "items" in candidate:
        return [_validate_suite(candidate, f"kv-suite-{idx + 1}")]
    return []


def load_suites_from_kv(
    api_base: str, api_key: str, timeout_s: float = 30.0
) -> list[dict]:
    url = api_base.rstrip("/") + "/api/v1/kv/eval_suite"
    headers = {"Accept": "application/json"}
    if api_key:
        headers["Authorization"] = "Bearer " + api_key
    req = urllib.request.Request(url, headers=headers, method="GET")
    try:
        with urllib.request.urlopen(req, timeout=timeout_s) as resp:
            payload = json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as exc:
        raise ValueError(f"KV eval_suite fetch failed with HTTP {exc.code}") from exc
    except (urllib.error.URLError, TimeoutError, OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"KV eval_suite fetch failed: {exc}") from exc

    entries = []
    if isinstance(payload, dict):
        if isinstance(payload.get("items"), list):
            entries = payload["items"]
        elif isinstance(payload.get("data"), list):
            entries = payload["data"]
    elif isinstance(payload, list):
        entries = payload

    suites: list[dict] = []
    for idx, entry in enumerate(entries):
        suites.extend(_unwrap_kv_suite(entry, idx))
    if not suites:
        raise ValueError("no eval suites found in KV eval_suite entries")
    return suites


def load_offline_fixture(path: str) -> dict[str, str]:
    with open(path, "r", encoding="utf-8") as fh:
        try:
            data = json.load(fh)
        except json.JSONDecodeError as exc:
            raise ValueError(
                f"invalid JSON in offline fixture {path}: {exc.msg}"
            ) from exc
    mapping = data
    if isinstance(data, dict) and isinstance(data.get("results"), (dict, list)):
        mapping = data["results"]
    out: dict[str, str] = {}
    if isinstance(mapping, dict):
        for k, v in mapping.items():
            out[str(k)] = _js_str(v) if isinstance(v, (str, int, float)) else str(v)
        return out
    if isinstance(mapping, list):
        for row in mapping:
            if isinstance(row, dict) and isinstance(row.get("prompt"), str):
                val = row.get("text", row.get("answer", ""))
                out[row["prompt"]] = "" if val is None else str(val)
        if out:
            return out
    raise ValueError(
        f"offline fixture {path} must map prompt strings to answer strings"
    )


def _fetch_live_answer(
    prompt: str,
    model: str,
    api_base: str,
    api_key: str,
    timeout_s: float,
    status_counts: dict,
    status_lock,
) -> tuple[str, bool, str | None, int | None]:
    url = api_base.rstrip("/") + "/openai/v1/chat/completions"
    body = json.dumps(
        {
            "model": model,
            "messages": [{"role": "user", "content": prompt}],
            "stream": False,
            "temperature": 0.2,
            "max_tokens": 2048,
        }
    ).encode("utf-8")
    headers = {"Content-Type": "application/json"}
    if api_key:
        headers["Authorization"] = "Bearer " + api_key

    last_detail = "request failed"
    for attempt in range(2):
        req = urllib.request.Request(url, data=body, headers=headers, method="POST")
        try:
            with urllib.request.urlopen(req, timeout=timeout_s) as resp:
                raw = resp.read().decode("utf-8")
                code = getattr(resp, "status", 200)
                with status_lock:
                    status_counts[str(code)] = status_counts.get(str(code), 0) + 1
                try:
                    obj = json.loads(raw)
                    content = obj["choices"][0]["message"]["content"]
                    if not isinstance(content, str):
                        return "", False, None, code
                    return content, True, None, code
                except (ValueError, KeyError, IndexError, TypeError) as exc:
                    last_detail = f"malformed response: {exc}"
                    break
        except urllib.error.HTTPError as exc:
            snippet = exc.read()[:300].decode("utf-8", "replace")
            with status_lock:
                status_counts[str(exc.code)] = status_counts.get(str(exc.code), 0) + 1
            detail = f"HTTP {exc.code}"
            if snippet.strip():
                detail += ": " + snippet.strip()[:160]
            return "", False, detail, exc.code
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            last_detail = f"transport error: {exc}"
            if attempt == 0:
                time.sleep(1.0)
                continue
    return "", False, last_detail, None


def _item_passed_flag(row: dict) -> bool:
    if "passed" in row:
        return row["passed"] is True
    return (float(row.get("score") or 0.0)) >= 0.6


def _baseline_passed(row: dict) -> bool:
    if "passed" in row:
        return bool(row["passed"])
    try:
        return float(row.get("score") or 0.0) >= 0.6
    except (TypeError, ValueError):
        return False


def _load_baseline(path: str) -> tuple[dict[str, bool], float]:
    with open(path, "r", encoding="utf-8") as fh:
        try:
            data = json.load(fh)
        except json.JSONDecodeError as exc:
            raise ValueError(
                f"invalid JSON in baseline file {path}: {exc.msg}"
            ) from exc
    if not isinstance(data, dict) or not isinstance(data.get("results"), list):
        raise ValueError(
            f"baseline file {path} must be a report object with a results list"
        )
    mapping: dict[str, bool] = {}
    scores = []
    for row in data["results"]:
        if isinstance(row, dict) and isinstance(row.get("prompt"), str):
            mapping[row["prompt"]] = _baseline_passed(row)
            if isinstance(row.get("score"), (int, float)):
                scores.append(float(row["score"]))
    avg = data.get("avgScore")
    if not isinstance(avg, (int, float)):
        summary = data.get("summary")
        avg = summary.get("avgScore") if isinstance(summary, dict) else None
    if not isinstance(avg, (int, float)):
        avg = (sum(scores) / len(scores)) if scores else 0.0
    return mapping, float(avg)


def run_gates(
    suites: list[dict],
    offline_map: dict[str, str] | None,
    api_base: str,
    api_key: str,
    cli_model: str,
    timeout_s: float,
    concurrency: int,
    min_pass_rate: float,
    max_regressions: int,
    baseline_path: str | None,
) -> dict:
    flat_items: list[tuple[dict, str | None]] = []
    for suite in suites:
        for item in suite["items"]:
            flat_items.append((item, suite.get("model")))

    total_jobs = len(flat_items)
    resolved_models = [
        str(item.get("model") or suite_model or cli_model or "")
        for item, suite_model in flat_items
    ]
    if offline_map is None and any(not m for m in resolved_models):
        raise ValueError("live mode requires --model or a model on every suite/item")

    status_counts: dict[str, int] = {}
    status_lock = threading.Lock()

    def eval_one(idx: int) -> dict:
        item, suite_model = flat_items[idx]
        prompt = item["prompt"]
        model = resolved_models[idx]
        if offline_map is not None:
            if prompt in offline_map:
                answer = offline_map[prompt]
                ok = True
                sc = score_eval_answer(answer, item)
                details = list(sc["details"])
                return {
                    "prompt": prompt,
                    "score": sc["score"],
                    "passed": bool(sc["passed"]),
                    "details": details,
                    "text": answer[:MAX_TEXT_CHARS],
                    "answer": answer[:MAX_TEXT_CHARS],
                    "ok": ok,
                    "model": model,
                }
            sc = score_eval_answer("", item)
            details = list(sc["details"]) + ["missing fixture answer"]
            return {
                "prompt": prompt,
                "score": sc["score"],
                "passed": False,
                "details": details,
                "text": "",
                "answer": "",
                "ok": False,
                "model": model,
            }

        answer, ok, err_detail, _code = _fetch_live_answer(
            prompt, model, api_base, api_key, timeout_s, status_counts, status_lock
        )
        if not ok:
            return {
                "prompt": prompt,
                "score": 0,
                "passed": False,
                "details": [err_detail or "request failed"],
                "text": answer[:MAX_TEXT_CHARS],
                "answer": answer[:MAX_TEXT_CHARS],
                "ok": False,
                "model": model,
            }
        sc = score_eval_answer(answer, item)
        return {
            "prompt": prompt,
            "score": sc["score"],
            "passed": bool(sc["passed"]),
            "details": sc["details"],
            "text": answer[:MAX_TEXT_CHARS],
            "answer": answer[:MAX_TEXT_CHARS],
            "ok": True,
            "model": model,
        }

    workers = max(1, min(int(concurrency or 1), 8))
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        results = list(pool.map(eval_one, range(total_jobs)))

    total = len(results)
    passed_count = sum(1 for r in results if r["passed"])
    pass_rate_pct = _round1((passed_count / total) * 100.0) if total else 0.0
    pass_rate_fraction = (passed_count / total) if total else 0.0
    avg_score = (
        _round3(sum(float(r["score"]) for r in results) / total) if total else 0.0
    )

    regressions = 0
    regressed_prompts: list[str] = []
    avg_score_delta = None
    if baseline_path:
        baseline_map, baseline_avg = _load_baseline(baseline_path)
        for r in results:
            if baseline_map.get(r["prompt"]) is True and not r["passed"]:
                regressions += 1
                regressed_prompts.append(r["prompt"])
        avg_score_delta = _round3(avg_score - baseline_avg)

    mpr = float(min_pass_rate)
    gate_pass = (pass_rate_fraction >= mpr - 1e-12) and (regressions <= max_regressions)

    suite_summaries = []
    cursor = 0
    for suite in suites:
        n = len(suite["items"])
        chunk = results[cursor : cursor + n]
        cursor += n
        sp = sum(1 for r in chunk if r["passed"])
        suite_summaries.append(
            {
                "name": suite["name"],
                "total": n,
                "passed": sp,
                "passRate": _round1((sp / n) * 100.0) if n else 0.0,
            }
        )

    models_used = sorted({m for m in resolved_models if m})
    model_label = cli_model or (
        models_used[0]
        if len(models_used) == 1
        else ",".join(models_used) or "offline-fixture"
    )

    return {
        "model": model_label,
        "timestamp": dt.datetime.now(dt.timezone.utc).isoformat(),
        "total": total,
        "passed": passed_count,
        "passRate": pass_rate_pct,
        "passRateFraction": pass_rate_fraction,
        "avgScore": avg_score,
        "summary": {
            "total": total,
            "passed": passed_count,
            "passRate": pass_rate_pct,
            "passRateFraction": pass_rate_fraction,
            "avgScore": avg_score,
            "regressions": regressions,
            "regressedPrompts": regressed_prompts,
            "avgScoreDelta": avg_score_delta,
            "gatePass": gate_pass,
            "minPassRate": mpr,
            "maxRegressions": max_regressions,
        },
        "suites": suite_summaries,
        "httpStatusCounts": status_counts,
        "results": results,
    }


def build_arg_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        description="Run WebUI-compatible eval suites with regression gates (exit 0 pass, 1 gate fail, 2 config error).",
    )
    p.add_argument("--suite-file", action="append", help="Suite JSON file (repeatable)")
    p.add_argument(
        "--from-kv",
        action="store_true",
        help="Fetch saved eval_suite items from API KV",
    )
    p.add_argument(
        "--offline-fixture",
        help="JSON file mapping prompt strings to canned answers (no HTTP)",
    )
    p.add_argument(
        "--api-base",
        default=os.environ.get("COWABUNGA_EVAL_BASE_URL", "http://127.0.0.1:8080"),
        help="API base URL",
    )
    p.add_argument(
        "--api-key",
        default=os.environ.get("COWABUNGA_EVAL_API_KEY")
        or os.environ.get("OPENAI_API_KEY", ""),
        help="Bearer API key (or COWABUNGA_EVAL_API_KEY env)",
    )
    p.add_argument(
        "--model",
        default=os.environ.get("COWABUNGA_EVAL_MODEL", ""),
        help="Default model for live runs",
    )
    p.add_argument(
        "--baseline", help="Previous report JSON for pass-to-fail regression comparison"
    )
    p.add_argument(
        "--output", help="Write pretty JSON report to this path (parent dirs created)"
    )
    p.add_argument(
        "--min-pass-rate",
        type=float,
        default=0.8,
        help="Minimum pass rate: fraction <= 1.0 (default 0.8) or percentage > 1.0 up to 100 (e.g. 80)",
    )
    p.add_argument(
        "--max-regressions",
        type=int,
        default=0,
        help="Allowed baseline pass-to-fail regressions (default 0)",
    )
    p.add_argument(
        "--timeout",
        type=float,
        default=120.0,
        help="Per-request HTTP timeout seconds (default 120)",
    )
    p.add_argument(
        "--concurrency",
        type=int,
        default=4,
        help="Concurrent live requests 1..8 (default 4)",
    )
    return p


def main(argv=None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    try:
        if not args.suite_file and not args.from_kv:
            raise ValueError("at least one --suite-file or --from-kv is required")
        mpr = float(args.min_pass_rate)
        if not math.isfinite(mpr) or mpr < 0 or mpr > 100:
            raise ValueError(
                "--min-pass-rate must be between 0 and 100 (or 0..1 fraction)"
            )
        if mpr > 1.0:
            mpr = mpr / 100.0
        if args.max_regressions < 0:
            raise ValueError("--max-regressions must be >= 0")
        if args.timeout <= 0:
            raise ValueError("--timeout must be > 0")

        suites: list[dict] = []
        for path in args.suite_file or []:
            suites.extend(load_suite_file(path))

        if args.from_kv:
            suites.extend(load_suites_from_kv(args.api_base, args.api_key))

        offline_map = (
            load_offline_fixture(args.offline_fixture) if args.offline_fixture else None
        )

        report = run_gates(
            suites=suites,
            offline_map=offline_map,
            api_base=args.api_base,
            api_key=args.api_key,
            cli_model=args.model,
            timeout_s=args.timeout,
            concurrency=args.concurrency,
            min_pass_rate=mpr,
            max_regressions=args.max_regressions,
            baseline_path=args.baseline,
        )

        if args.output:
            out_path = os.path.abspath(args.output)
            os.makedirs(os.path.dirname(out_path), exist_ok=True)
            with open(out_path, "w", encoding="utf-8") as fh:
                json.dump(report, fh, indent=2)
                fh.write("\n")

        for s in report["suites"]:
            print(
                f"Suite {s['name']}: passed {s['passed']}/{s['total']} ({s['passRate']:.1f}%)"
            )
        s = report["summary"]
        verdict_word = "PASS" if s["gatePass"] else "FAIL"
        print(
            f"{verdict_word} gate: pass rate {s['passRate']:.1f}% (min {s['minPassRate'] * 100.0:.1f}%), "
            f"regressions {s['regressions']} (max {s['maxRegressions']}), avg score {s['avgScore']:.3f}"
        )
        if s["regressedPrompts"]:
            shown = s["regressedPrompts"][:20]
            print("Regressed prompts: " + "; ".join(shown))
        return 0 if s["gatePass"] else 1
    except (ValueError, OSError) as exc:
        print(f"eval gate configuration/input error: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
