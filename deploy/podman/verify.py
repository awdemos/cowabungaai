#!/usr/bin/env python3
"""End-to-end verification of the rootless Podman CowabungaAI stack and GPU mesh."""

import base64
import json
import os
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
API = "http://127.0.0.1:18080"
UI = "http://127.0.0.1:13000"
TURSO = "http://127.0.0.1:18082"

CONTAINERS = {
    "cowabungaai-turso": ("turso", 8080, "auto"),
    "cowabungaai-llama-cpp": ("llama-cpp", 50051, "python"),
    "cowabungaai-embeddings": ("embeddings", 50051, "python"),
    "cowabungaai-repeater": ("repeater", 50051, "python"),
    "cowabungaai-rust-repeater": ("rust-repeater", 50051, "auto"),
    "cowabungaai-api": ("api", 8080, "python"),
    "cowabungaai-ui": ("ui", 3000, "auto"),
}

MESH_TARGETS = {
    "turso": ("turso", 8080),
    "api": ("api", 8080),
    "llama-cpp": ("llama-cpp", 50051),
    "embeddings": ("embeddings", 50051),
    "repeater": ("repeater", 50051),
    "rust-repeater": ("rust-repeater", 50051),
    "ui": ("ui", 3000),
}

RESULTS = []


def record(name, ok, detail=""):
    status = "PASS" if ok else "FAIL"
    print(f"[{status}] {name}" + (f": {detail}" if detail else ""), flush=True)
    RESULTS.append({"name": name, "ok": bool(ok), "detail": str(detail)})


def run(cmd, timeout=60):
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    return p.returncode, p.stdout.strip(), p.stderr.strip()


def load_env():
    env = {}
    env_path = os.path.join(HERE, ".env")
    if os.path.exists(env_path):
        with open(env_path) as f:
            for line in f:
                line = line.strip()
                if line and "=" in line and not line.startswith("#"):
                    k, v = line.split("=", 1)
                    env[k] = v
    secrets_dir = os.environ.get("COWABUNGA_SECRETS_DIR", os.path.join(HERE, "secrets"))
    if "API_KEY" not in env and os.path.exists(os.path.join(secrets_dir, "API_KEY.priv")):
        rc, out, err = run(
            [sys.executable, os.path.join(HERE, "tpm_secrets.py"), "get", "API_KEY"],
            timeout=60,
        )
        if rc != 0 or not out:
            raise RuntimeError(f"TPM unseal of API_KEY failed: {err}")
        env["API_KEY"] = out
    return env


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


OPENER = urllib.request.build_opener(NoRedirect)
FOLLOW_OPENER = urllib.request.build_opener()


def http(method, url, data=None, headers=None, timeout=60, follow=False):
    hdrs = dict(headers or {})
    body = data
    if isinstance(data, (dict, list)):
        body = json.dumps(data).encode()
        hdrs.setdefault("Content-Type", "application/json")
    elif isinstance(data, str):
        body = data.encode()
    req = urllib.request.Request(url, data=body, headers=hdrs, method=method)
    opener = FOLLOW_OPENER if follow else OPENER
    try:
        with opener.open(req, timeout=timeout) as r:
            raw = r.read()
            return r.status, {k.lower(): v for k, v in r.headers.items()}, raw
    except urllib.error.HTTPError as e:
        return e.code, {k.lower(): v for k, v in e.headers.items()}, e.read()


def sqld_query(statements):
    reqs = []
    for s in statements:
        sql = s["sql"] if isinstance(s, dict) else s
        item = {"type": "execute", "stmt": {"sql": sql}}
        if isinstance(s, dict) and s.get("params"):
            item["stmt"]["args"] = [
                {"type": "text", "value": str(v)} if v is not None else {"type": "null", "value": None}
                for v in s["params"]
            ]
        reqs.append(item)
    st, _, raw = http("POST", f"{TURSO}/v2/pipeline", {"requests": reqs})
    assert st == 200, f"sqld HTTP {st}: {raw[:200]}"
    body = json.loads(raw)
    return body.get("results", [])


def sqld_scalar(sql):
    res = sqld_query([sql])
    assert res and res[0]["type"] == "ok", f"SQL error: {res}"
    rows = res[0]["response"]["result"]["rows"]
    return rows[0][0]["value"] if rows and rows[0] else None


def main():
    env = load_env()
    api_key = env["API_KEY"]
    auth = {"Authorization": f"Bearer {api_key}"}

    print("=== 1. Container runtime and Talos retirement checks ===", flush=True)
    rc, out, _ = run(["talosctl", "config", "info"])
    record("Talos config context unset", "no context is set" in (out + _), out.strip().splitlines()[0] if out else "")

    rc, out, _ = run(["podman", "network", "exists", "cowabungaai-net"])
    record("Podman network cowabungaai-net exists", rc == 0)

    for name in CONTAINERS:
        rc, status, _ = run(["podman", "inspect", "-f", "{{.State.Status}}", name])
        record(f"Container {name} running", rc == 0 and status == "running", f"state={status}")

    print("\n=== 2. NVIDIA GPU visibility from every node ===", flush=True)
    _, host_uuid, _ = run(["nvidia-smi", "--query-gpu=uuid", "--format=csv,noheader"])
    _, host_mem_before, _ = run(["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader"])
    print(f"Host GPU UUID={host_uuid}, memory.used={host_mem_before} MiB before inference burst", flush=True)

    for name in CONTAINERS:
        rc, out, err = run([
            "podman", "exec", name, "nvidia-smi",
            "--query-gpu=name,uuid,driver_version,memory.used,memory.free", "--format=csv,noheader",
        ])
        same_gpu = host_uuid in out
        record(f"GPU visible inside {name}", rc == 0 and same_gpu and "RTX 4060 Ti" in out,
               out if rc == 0 else err[:160])

    print("\n=== 3. Full node-to-node TCP mesh matrix ===", flush=True)

    def build_py_probe(target_map):
        return (
            "import socket\n"
            f"targets = {target_map!r}\n"
            "ok = []\n"
            "bad = []\n"
            "for k, (h, p) in targets.items():\n"
            "    try:\n"
            "        s = socket.create_connection((h, p), timeout=3); s.close(); ok.append(k)\n"
            "    except Exception as e:\n"
            "        bad.append(f'{k}:{e}')\n"
            "print('OK=' + ','.join(ok))\n"
            "print('BAD=' + ';'.join(bad))\n"
        )

    py_probe = build_py_probe({k: (v[0], v[1]) for k, v in MESH_TARGETS.items()})
    node_probe = (
        "const net=require('net');"
        f"const targets={json.dumps({k: [v[0], v[1]] for k, v in MESH_TARGETS.items()})};"
        "let pending=Object.keys(targets).length, ok=[], bad=[];"
        "for(const [k,[h,p]] of Object.entries(targets)){"
        "const s=net.connect({host:h,port:p,timeout:3000});"
        "s.on('connect',()=>{ok.push(k);s.end();done();});"
        "s.on('error',e=>{bad.push(k+':'+e.code);done();});"
        "s.on('timeout',()=>{s.destroy();bad.push(k+':timeout');done();});}"
        "function done(){if(--pending===0){console.log('OK='+ok.join(','));console.log('BAD='+bad.join(';'));}}"
    )
    for cname, (_, _, kind) in CONTAINERS.items():
        if kind == "python":
            rc, out, err = run(["podman", "exec", cname, "python3", "-c", py_probe], timeout=30)
            if rc != 0:
                rc, out, err = run(["podman", "exec", cname, "python", "-c", py_probe], timeout=30)
        elif kind == "node":
            rc, out, err = run(["podman", "exec", cname, "node", "-e", node_probe], timeout=30)
        else:
            rc, which, _ = run(["podman", "exec", cname, "sh", "-c", "command -v python3 || command -v python || true"])
            if which:
                rc, out, err = run(["podman", "exec", cname, which.splitlines()[0], "-c", py_probe], timeout=30)
            else:
                rc_pid, pid, _ = run(["podman", "inspect", "-f", "{{.State.Pid}}", cname])
                ip_targets = {}
                for k, (svc_name, port) in MESH_TARGETS.items():
                    for cn, (alias, _, _) in CONTAINERS.items():
                        if alias == svc_name:
                            _, ip, _ = run(["podman", "inspect", "-f", "{{(index .NetworkSettings.Networks \"cowabungaai-net\").IPAddress}}", cn])
                            ip_targets[k] = (ip.strip(), port)
                py_probe_ip = build_py_probe(ip_targets)
                rc, out, err = run([
                    "/usr/bin/nsenter", f"--user=/proc/{pid}/ns/user", f"--net=/proc/{pid}/ns/net", "/usr/bin/python3", "-c", py_probe_ip
                ], timeout=30)
        lines = {l.split("=", 1)[0]: l.split("=", 1)[1] for l in out.splitlines() if "=" in l}
        ok_list = [x for x in lines.get("OK", "").split(",") if x]
        bad_str = lines.get("BAD", "parse-failure")
        ok = rc == 0 and bad_str == "" and len(ok_list) == len(MESH_TARGETS)
        record(f"TCP mesh from {cname} to all {len(MESH_TARGETS)} service endpoints", ok, out.replace("\n", " | ") or err[:120])

    # SQL reachability from API container using python urllib inside API container
    rc, out, err = run([
        "podman", "exec", "cowabungaai-api", "python", "-c",
        "import urllib.request,json; r=urllib.request.urlopen(urllib.request.Request('http://turso:8080/v2/pipeline',data=json.dumps({'requests':[{'type':'execute','stmt':{'sql':'SELECT count(*) FROM users'}}]}).encode(),headers={'Content-Type':'application/json'})); print(r.status)",
    ], timeout=30)
    record("SQL query from API container to turso:8080", rc == 0 and "200" in out, out or err[:150])

    print("\n=== 4. Model backend GPU compute & OpenAI API checks ===", flush=True)
    st, _, raw = http("GET", f"{API}/healthz")
    record("API /healthz", st == 200 and json.loads(raw).get("status") == "ok", raw.decode()[:120])
    st, _, raw = http("GET", f"{API}/ready")
    ready_body = json.loads(raw) if st == 200 else {}
    record("API /ready reports database+models ready", st == 200 and ready_body.get("ready") is True, raw.decode()[:200])

    st, _, _ = http("GET", f"{API}/openai/v1/models")
    record("Unauthenticated /openai/v1/models rejected", st in (401, 403), f"status={st}")

    import hashlib as _hl
    bad_u = "deadbeef" * 8
    bad_c = _hl.sha256(bad_u.encode()).hexdigest()[:8]
    fake_key = f"lfai_{bad_u}_{bad_c}"
    st_bad, _, _ = http("GET", f"{API}/openai/v1/models", headers={"Authorization": f"Bearer {fake_key}"})
    record("Well-formed but unknown API key rejected (DB lookup check)", st_bad in (401, 403), f"status={st_bad}")

    st, _, raw = http("GET", f"{API}/openai/v1/models", headers=auth)
    models = [m["id"] for m in json.loads(raw).get("data", [])] if st == 200 else []
    record("Authenticated /openai/v1/models lists all 4 models", st == 200 and len(models) == 4,
           f"models={sorted(models)}")

    _, logs_out, logs_err = run(["podman", "logs", "cowabungaai-llama-cpp"])
    combined_logs = logs_out + "\n" + logs_err
    cuda_lines = [l for l in combined_logs.splitlines() if "CUDA" in l or "offload" in l.lower()]
    _, llama_pid, _ = run(["podman", "inspect", "-f", "{{.State.Pid}}", "cowabungaai-llama-cpp"])
    _, gpu_procs, _ = run(["nvidia-smi", "--query-compute-apps=pid,used_memory", "--format=csv,noheader,nounits"])
    llama_gpu_mem = 0
    for line in gpu_procs.splitlines():
        parts = [p.strip() for p in line.split(",")]
        if len(parts) == 2 and parts[0] == llama_pid and parts[1].isdigit():
            llama_gpu_mem = int(parts[1])
    record("llama-cpp LFM3 backend process holds model weights on RTX 4060 Ti",
           llama_gpu_mem >= 400,
           f"llama_host_pid={llama_pid} gpu_mem_mib={llama_gpu_mem}; sample_log={(cuda_lines[-1][:120] if cuda_lines else 'none')}")

    st, _, raw = http("POST", f"{API}/openai/v1/chat/completions", {
        "model": "lfm3",
        "messages": [{"role": "user", "content": "In one short sentence, say hello from LFM3."}],
        "max_tokens": 48,
        "temperature": 0.1,
    }, headers=auth, timeout=180)
    try:
        body = json.loads(raw)
        text = body["choices"][0]["message"]["content"]
        usage = body.get("usage")
        record("GPU LLM chat completion (lfm3) non-empty response", st == 200 and len(text.strip()) > 0,
               f"content={text.strip()!r} usage={usage}")
    except Exception as e:
        record("GPU LLM chat completion (lfm3) non-empty response", False, f"st={st} body={raw[:300]!r}")

    _, host_mem_after_load, _ = run(["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader"])

    # Streaming SSE chat completion from GPU model
    st, _, raw = http("POST", f"{API}/openai/v1/chat/completions", {
        "model": "lfm3",
        "messages": [{"role": "user", "content": "Count from one to five."}],
        "max_tokens": 48,
        "stream": True,
    }, headers=auth, timeout=180)
    stream_txt = raw.decode(errors="replace")
    record("GPU LLM streaming SSE returns chunks and [DONE]",
           st == 200 and "[DONE]" in stream_txt and "data:" in stream_txt,
           f"chunks={stream_txt.count('data:')} tail={stream_txt[-80:]!r}")

    # Concurrent GPU inference burst while sampling GPU utilization and compute apps
    burst_ok = []
    peak_util = [0]
    stop_sampler = threading.Event()

    def sampler():
        while not stop_sampler.is_set():
            rc, out, _ = run(["nvidia-smi", "--query-gpu=utilization.gpu", "--format=csv,noheader,nounits"])
            if rc == 0 and out.isdigit():
                peak_util[0] = max(peak_util[0], int(out))
            stop_sampler.wait(0.5)

    def worker(i):
        st_, _, raw_ = http("POST", f"{API}/openai/v1/chat/completions", {
            "model": "lfm3",
            "messages": [{"role": "user", "content": f"Write a short poem about GPU number {i}."}],
            "max_tokens": 96,
            "temperature": 0.7,
        }, headers=auth, timeout=180)
        burst_ok.append(st_ == 200 and len(raw_) > 50)

    ths = [threading.Thread(target=worker, args=(i,)) for i in range(3)]
    sam = threading.Thread(target=sampler)
    sam.start()
    for t in ths:
        t.start()
    for t in ths:
        t.join(timeout=180)
    stop_sampler.set()
    sam.join(timeout=2)
    record("Concurrent GPU inference burst (3 parallel requests) all succeed", len(burst_ok) == 3 and all(burst_ok),
           f"success={sum(burst_ok)}/3 peak_gpu_util_sampled={peak_util[0]}%")

    # Embeddings via GPU ONNX Runtime
    _, emb_out, emb_err = run(["podman", "logs", "cowabungaai-embeddings"])
    emb_all = emb_out + "\n" + emb_err
    provider_lines = [l for l in emb_all.splitlines() if "ONNX Runtime active providers" in l]
    _, emb_pid, _ = run(["podman", "inspect", "-f", "{{.State.Pid}}", "cowabungaai-embeddings"])
    _, gpu_procs, _ = run(["nvidia-smi", "--query-compute-apps=pid,used_memory", "--format=csv,noheader,nounits"])
    emb_gpu_mem = 0
    for line in gpu_procs.splitlines():
        parts = [p.strip() for p in line.split(",")]
        if len(parts) == 2 and parts[0] == emb_pid and parts[1].isdigit():
            emb_gpu_mem = int(parts[1])
    record("Embeddings LFM2.5-Embedding-350M backend process runs on RTX 4060 Ti (GPU memory attribution)",
           emb_gpu_mem >= 250, f"emb_host_pid={emb_pid} gpu_mem_mib={emb_gpu_mem}")

    st, _, raw = http("POST", f"{API}/openai/v1/embeddings", {
        "model": "text-embeddings",
        "input": ["CowabungaAI on Podman with NVIDIA GPU", "second sentence for embedding"],
    }, headers=auth, timeout=120)
    try:
        emb_body = json.loads(raw)
        vecs = [d["embedding"] for d in emb_body["data"]]
        import math
        norms = [math.sqrt(sum(x * x for x in v)) for v in vecs] if vecs else []
        record("Embeddings OpenAI API returns L2-normalized 1024-dim LFM vectors for 2 inputs",
               st == 200 and len(vecs) == 2 and len(vecs[0]) == 1024 and all(0.99 <= n <= 1.01 for n in norms),
               f"count={len(vecs)} dims={len(vecs[0]) if vecs else 0} norms={[round(n, 4) for n in norms]}")
    except Exception as e:
        record("Embeddings OpenAI API returns L2-normalized 1024-dim LFM vectors for 2 inputs", False, f"st={st} body={raw[:300]!r}")

    # Echo backends
    for m in ("repeater", "rust-repeater"):
        st, _, raw = http("POST", f"{API}/openai/v1/chat/completions", {
            "model": m,
            "messages": [{"role": "user", "content": f"ping-{m}"}],
            "max_tokens": 16,
        }, headers=auth, timeout=60)
        try:
            content = json.loads(raw)["choices"][0]["message"]["content"]
            record(f"Echo backend {m} round-trip", st == 200 and f"ping-{m}" in content, f"content={content!r}")
        except Exception:
            record(f"Echo backend {m} round-trip", False, f"st={st} body={raw[:200]!r}")

    print("\n=== 5. Turso DB persistence and schema checks ===", flush=True)
    cnt_keys = sqld_scalar("SELECT count(*) FROM api_keys")
    cnt_users = sqld_scalar("SELECT count(*) FROM users")
    record("Turso persisted api_keys and users tables via /v2/pipeline",
           int(cnt_keys) >= 1 and int(cnt_users) >= 1, f"api_keys={cnt_keys} users={cnt_users}")

    st, _, raw = http("POST", f"{API}/openai/v1/threads", {"metadata": {"origin": "podman-verify"}}, headers=auth)
    if st in (200, 201):
        tid = json.loads(raw)["id"]
        st2, _, raw2 = http("POST", f"{API}/openai/v1/threads/{tid}/messages",
                            {"role": "user", "content": "persisted thread message"}, headers=auth)
        db_tid = sqld_scalar(f"SELECT count(*) FROM thread_objects WHERE id = '{tid}'")
        db_mid = sqld_scalar(f"SELECT count(*) FROM message_objects WHERE thread_id = '{tid}'")
        record("OpenAI threads/messages CRUD persisted in Turso",
               st2 in (200, 201) and int(db_tid) == 1 and int(db_mid) == 1,
               f"thread_http={st} msg_http={st2} db_thread_rows={db_tid} db_msg_rows={db_mid}")
    else:
        record("OpenAI threads/messages CRUD persisted in Turso", False, f"create thread HTTP {st}: {raw[:200]!r}")

    print("\n=== 6. Rust Leptos UI (cowabunga-ui) checks ===", flush=True)
    st, _, raw = http("GET", f"{UI}/")
    html = raw.decode(errors="replace")
    record("Rust Leptos Studio root returns HTTP 200 and renders Studio app",
           st == 200 and 'id="app"' in html and "nav-prompts" in html and "nav-api" in html and "prefs-modal" in html,
           f"status={st} bytes={len(raw)}")
    record("Studio footer renders copyright notice",
           st == 200 and 'id="copyright-footer"' in html and "© 2026 CowabungaAI. All rights reserved." in html,
           f"status={st} footer_present={'copyright-footer' in html}")
    st_h, _, raw_h = http("GET", f"{UI}/healthz")
    try:
        ui_name = json.loads(raw_h).get("ui")
    except Exception:
        ui_name = None
    record("Rust UI /healthz healthy", st_h == 200 and ui_name == "cowabunga-ui-rust", raw_h.decode()[:120])

    st_c, _, raw_c = http("POST", f"{UI}/ui/chat", {
        "model": "lfm3",
        "messages": [{"role": "user", "content": "Say hello from the Rust UI proxy in a few words."}],
        "max_tokens": 32,
    }, timeout=120)
    try:
        content = json.loads(raw_c)["choices"][0]["message"]["content"]
        record("Rust UI server-side proxy /ui/chat returns GPU LLM completion", st_c == 200 and len(content.strip()) > 0,
               f"status={st_c} content={content.strip()!r}")
    except Exception:
        record("Rust UI server-side proxy /ui/chat returns GPU LLM completion", False, f"status={st_c} body={raw_c[:200]!r}")

    st_e, _, raw_e = http("POST", f"{UI}/ui/embeddings", {"model": "text-embeddings", "input": "rust ui embeddings"}, timeout=60)
    try:
        v = json.loads(raw_e)["data"][0]["embedding"]
        record("Rust UI server-side proxy /ui/embeddings returns 1024-dim vector", st_e == 200 and len(v) == 1024,
               f"status={st_e} dims={len(v)}")
    except Exception:
        record("Rust UI server-side proxy /ui/embeddings returns 1024-dim vector", False, f"status={st_e} body={raw_e[:200]!r}")

    print("\n=== 6b. Studio chatbot feature checks ===", flush=True)
    st_js, _, raw_js = http("GET", f"{UI}/static/app.js")
    record("Static /static/app.js served", st_js == 200 and len(raw_js) > 30000, f"bytes={len(raw_js)}")
    st_css, _, raw_css = http("GET", f"{UI}/static/app.css")
    record("Static /static/app.css served with zen + light theme rules",
           st_css == 200 and b"body.zen" in raw_css and b"data-theme" in raw_css, f"bytes={len(raw_css)}")

    st_md, _, raw_md = http("POST", f"{UI}/ui/markdown", {"text": "# Title\n\n**bold**\n\n```python\nprint(1)\n```\n\n<script>alert(1)</script>"})
    md_html = json.loads(raw_md).get("html", "") if st_md == 200 else ""
    record("Markdown endpoint renders code block wrapper and escapes raw script tags",
           st_md == 200 and "code-block" in md_html and "copy-code-btn" in md_html and "language-python" in md_html and "<script>" not in md_html,
           md_html[:140])

    st_p0, _, raw_p0 = http("GET", f"{UI}/ui/prefs")
    orig_prefs = json.loads(raw_p0) if st_p0 == 200 else {}
    test_prefs = dict(orig_prefs)
    test_prefs.update({"theme": "light", "font_size": 17, "temperature": 0.35, "send_on_enter": False})
    st_pu, _, _ = http("PUT", f"{UI}/ui/prefs", test_prefs)
    _, _, raw_pg = http("GET", f"{UI}/ui/prefs")
    got_prefs = json.loads(raw_pg) if raw_pg else {}
    record("User preferences PUT persists to Turso and GET reads back",
           st_pu == 200 and got_prefs.get("theme") == "light" and got_prefs.get("font_size") == 17 and got_prefs.get("send_on_enter") is False,
           f"theme={got_prefs.get('theme')} font_size={got_prefs.get('font_size')}")
    http("PUT", f"{UI}/ui/prefs", orig_prefs)

    st_pr, _, raw_pr = http("GET", f"{UI}/ui/prompts")
    prompts_list = json.loads(raw_pr) if st_pr == 200 else []
    builtins = [x for x in prompts_list if x.get("is_builtin")]
    record("System prompt library returns built-in presets", len(builtins) >= 8 and len(prompts_list) >= 8,
           f"builtins={len(builtins)} total={len(prompts_list)}")

    custom_p = {"id": f"verify-prompt-{int(time.time())}", "name": "Verify Prompt", "content": "Answer briefly about {{input}}", "description": "test", "is_builtin": False, "created_at": 0, "updated_at": 0}
    st_pc, _, _ = http("POST", f"{UI}/ui/prompts", custom_p)
    _, _, raw_pl2 = http("GET", f"{UI}/ui/prompts")
    pl2 = json.loads(raw_pl2) if raw_pl2 else []
    in_list = any(x.get("id") == custom_p["id"] for x in pl2)
    b_id = builtins[0]["id"] if builtins else "builtin-general"
    st_bup, _, _ = http("POST", f"{UI}/ui/prompts", {"id": b_id, "name": "hack", "content": "x", "is_builtin": False})
    st_del, _, _ = http("DELETE", f"{UI}/ui/prompts/{custom_p['id']}")
    _, _, raw_pl3 = http("GET", f"{UI}/ui/prompts")
    pl3 = json.loads(raw_pl3) if raw_pl3 else []
    gone = not any(x.get("id") == custom_p["id"] for x in pl3)
    record("Custom system prompt create/protect-builtin/delete lifecycle",
           st_pc == 200 and in_list and st_bup != 200 and st_del == 200 and gone,
           f"save={st_pc} in_list={in_list} builtin_overwrite={st_bup} delete={st_del} gone={gone}")

    tid = f"verify-ui-thread-{int(time.time())}"
    now_sec = int(time.time())
    thread_body = {
        "meta": {"id": tid, "title": "Verify UI Thread", "model": "lfm3", "updated_at": now_sec},
        "messages": [
            {"role": "user", "content": "hello ui persistence", "model": "lfm3"},
            {"role": "assistant", "content": "hi from lfm3", "model": "lfm3"},
        ],
    }
    st_ts, _, _ = http("POST", f"{UI}/ui/threads", thread_body)
    st_tg, _, raw_tg = http("GET", f"{UI}/ui/threads/{tid}")
    tg = json.loads(raw_tg) if st_tg == 200 else {}
    t_msgs = tg.get("messages", [])
    db_msg_cnt = sqld_scalar(f"SELECT count(*) FROM ui_messages WHERE thread_id = '{tid}'")
    http("DELETE", f"{UI}/ui/threads/{tid}")
    db_msg_after = sqld_scalar(f"SELECT count(*) FROM ui_messages WHERE thread_id = '{tid}'")
    record("Chat threads/messages persist in Turso ui_threads/ui_messages and delete cleanly",
           st_ts == 200 and len(t_msgs) == 2 and int(db_msg_cnt) == 2 and int(db_msg_after) == 0,
           f"save={st_ts} read_msgs={len(t_msgs)} db_rows={db_msg_cnt} after_del={db_msg_after}")

    st_sse, _, raw_sse = http("POST", f"{UI}/ui/chat/stream", {
        "model": "lfm3",
        "messages": [{"role": "user", "content": "Reply with the single word: STREAMOK"}],
        "max_tokens": 32,
        "temperature": 0.1,
    }, timeout=120)
    sse_txt = raw_sse.decode(errors="replace")
    sse_parts = []
    for block in sse_txt.split("\n\n"):
        for line in block.splitlines():
            if line.startswith("data:") and "[DONE]" not in line:
                try:
                    ev = json.loads(line[5:].strip())
                    delta = (ev.get("choices") or [{}])[0].get("delta") or {}
                    c = delta.get("content")
                    if isinstance(c, str):
                        sse_parts.append(c)
                except Exception:
                    pass
    sse_full = "".join(sse_parts)
    record("UI /ui/chat/stream SSE relays live LFM3 tokens and [DONE]",
           st_sse == 200 and "[DONE]" in sse_txt and len(sse_full.strip()) > 0,
           f"chunks={len(sse_parts)} text={sse_full.strip()[:100]!r}")

    st_kc, _, raw_kc = http("POST", f"{UI}/ui/keys", {"name": f"studio-verify-{int(time.time())}", "expires_days": 1})
    kc = json.loads(raw_kc) if st_kc == 200 else {}
    gen_key = kc.get("api_key", "")
    key_id = kc.get("id", "")
    record("API generator creates real lfai_ API key via /ui/keys",
           st_kc == 200 and gen_key.startswith("lfai_") and len(gen_key.split("_")) == 3,
           f"status={st_kc} key_len={len(gen_key)}")

    if gen_key:
        st_kt, _, raw_kt = http("POST", f"{UI}/ui/keys/test", {"key": gen_key})
        kt_ok = json.loads(raw_kt).get("ok") if raw_kt else False
        st_kch, _, raw_kch = http("POST", f"{UI}/ui/keys/test-chat", {"key": gen_key, "model": "lfm3", "prompt": "Reply with OK"}, timeout=90)
        kch_ok = json.loads(raw_kch).get("ok") if raw_kch else False
        record("Generated key authenticates on /ui/keys/test and runs live LFM3 inference via /ui/keys/test-chat",
               kt_ok is True and kch_ok is True, f"test_ok={kt_ok} test_chat_ok={kch_ok}")

        st_kl, _, raw_kl = http("GET", f"{UI}/ui/keys")
        kl = json.loads(raw_kl) if st_kl == 200 else []
        kl_list = kl if isinstance(kl, list) else kl.get("data", [])
        listed = any(x.get("id") == key_id for x in kl_list)
        st_kr, _, _ = http("DELETE", f"{UI}/ui/keys/{key_id}")
        _, _, raw_kt2 = http("POST", f"{UI}/ui/keys/test", {"key": gen_key})
        kt_ok2 = json.loads(raw_kt2).get("ok") if raw_kt2 else None
        record("Key listed then revoked via /ui/keys/{id}, and revoked key is rejected by API",
               listed and st_kr in (200, 204) and kt_ok2 is False,
               f"listed={listed} revoke_status={st_kr} post_revoke_test_ok={kt_ok2}")

    atid = f"verify-autotitle-{int(time.time())}"
    uq = "How do I optimize PostgreSQL index bloat on partitioned tables?"
    derived56 = uq[:56]
    now_s = int(time.time())
    http("POST", f"{UI}/ui/threads", {
        "meta": {"id": atid, "title": derived56, "model": "lfm3", "updated_at": now_s},
        "messages": [
            {"role": "user", "content": uq, "model": "lfm3"},
            {"role": "assistant", "content": "Use REINDEX CONCURRENTLY and tune autovacuum.", "model": "lfm3"},
        ],
    })
    st_at1, _, raw_at1 = http("POST", f"{UI}/ui/threads/{atid}/autotitle")
    at1 = json.loads(raw_at1) if st_at1 == 200 else {}
    new_title = at1.get("title", "")
    _, _, raw_t_after = http("GET", f"{UI}/ui/threads/{atid}")
    t_after = json.loads(raw_t_after).get("meta", {}).get("title", "")
    record("LFM3 generates short auto-title for new thread and persists to Turso",
           st_at1 == 200 and at1.get("auto") is True and 0 < len(new_title) <= 64 and new_title == t_after and "<" not in new_title,
           f"generated_title={new_title!r}")

    st_at2, _, raw_at2 = http("POST", f"{UI}/ui/threads/{atid}/autotitle")
    at2 = json.loads(raw_at2) if st_at2 == 200 else {}
    record("Auto-title is idempotent on already-titled thread",
           st_at2 == 200 and at2.get("auto") is False and at2.get("title") == new_title, f"second_auto={at2.get('auto')}")

    http("POST", f"{UI}/ui/threads", {
        "meta": {"id": atid, "title": "My Manual Title", "model": "lfm3", "updated_at": now_s},
        "messages": [{"role": "user", "content": uq, "model": "lfm3"}],
    })
    st_at3, _, raw_at3 = http("POST", f"{UI}/ui/threads/{atid}/autotitle")
    at3 = json.loads(raw_at3) if st_at3 == 200 else {}
    record("Manual user title never overwritten by auto-title",
           st_at3 == 200 and at3.get("auto") is False and at3.get("title") == "My Manual Title",
           f"title={at3.get('title')!r}")
    http("DELETE", f"{UI}/ui/threads/{atid}")

    print("\n=== 7. GPU memory summary after load ===", flush=True)
    _, host_mem_final, _ = run(["nvidia-smi", "--query-gpu=memory.used,memory.free,utilization.gpu", "--format=csv,noheader"])
    _, procs, _ = run(["nvidia-smi", "--query-compute-apps=pid,process_name,used_memory", "--format=csv,noheader"])
    print(f"Host GPU now (used, free, util): {host_mem_final}", flush=True)
    print(f"Compute processes:\n{procs}", flush=True)
    # Other pre-existing services must still be healthy
    rc_lfm, out_lfm, _ = run(["curl", "-fsS", "-m", "5", "http://127.0.0.1:11434/api/tags"])
    record("Pre-existing Ollama service still healthy (untouched)", rc_lfm == 0, out_lfm[:80])
    rc_dec, out_dec, _ = run(["curl", "-fsS", "-m", "5", "http://127.0.0.1:30000/health"])
    if rc_dec != 0:
        rc_dec, out_dec, _ = run(["curl", "-s", "-o", "/dev/null", "-w", "%{http_code}", "-m", "5", "http://127.0.0.1:30000/docs"])
        rc_dec = 0 if out_dec.strip() in ("200", "404", "422") else 1
    record("Pre-existing regicide-decision GPU service still responding", rc_dec == 0, f"probe={out_dec[:40]}")

    report_path = os.path.join(HERE, "build", "verify-report.json")
    os.makedirs(os.path.dirname(report_path), exist_ok=True)
    with open(report_path, "w") as f:
        json.dump({"passed": sum(r["ok"] for r in RESULTS), "total": len(RESULTS), "results": RESULTS}, f, indent=2)

    passed = sum(r["ok"] for r in RESULTS)
    total = len(RESULTS)
    print(f"\nSUMMARY: {passed}/{total} checks passed. Report: {report_path}", flush=True)
    sys.exit(0 if passed == total else 1)


if __name__ == "__main__":
    main()
