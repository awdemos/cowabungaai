#!/usr/bin/env python3
"""Render and docs consistency checks for CowabungaAI chart/Zarf packaging."""

import re
import subprocess
import sys
import tempfile
from pathlib import Path
from urllib.parse import urlsplit

import yaml

ROOT = Path(__file__).resolve().parents[2]
API_CHART = "packages/api/chart"
UI_CHART = "packages/ui/chart"
PLACEHOLDER_HOST = "openai-model-gateway"


def render(chart, release="cowabunga", namespace="cowabungaai", extra=()):
    cmd = ["helm", "template", release, chart, "-n", namespace, *extra]
    out = subprocess.check_output(cmd, cwd=ROOT, text=True)
    assert "<no value>" not in out, f"unrendered <no value> in {chart}: {out[:400]}"
    return out, [d for d in yaml.safe_load_all(out) if d]


def find_kind(docs, kind):
    return [d for d in docs if d.get("kind") == kind]


def container_env(dep, suffix="container"):
    containers = dep["spec"]["template"]["spec"]["containers"]
    c = next(c for c in containers if c["name"].endswith(suffix))
    env = c.get("env") or []
    names = [e["name"] for e in env]
    assert len(names) == len(set(names)), f"duplicate env names: {names}"
    return c, {e["name"]: e for e in env}, env


def assert_secret_env_only(env_list, name):
    matches = [e for e in env_list if e.get("name") == name]
    assert (
        len(matches) == 1
    ), f"expected exactly one {name} env entry, got {len(matches)}"
    entry = matches[0]
    assert "value" not in entry, f"{name} must not use plain value: {entry}"
    ref = (entry.get("valueFrom") or {}).get("secretKeyRef") or {}
    assert ref.get("name") and ref.get(
        "key"
    ), f"{name} missing secretKeyRef name/key: {entry}"
    return ref


def zarf_defaults(zarf_path):
    doc = yaml.safe_load((ROOT / zarf_path).read_text())
    return {v["name"]: v.get("default", "") for v in (doc.get("variables") or [])}


def substitute_zarf(text, defaults, overrides):
    text = text.replace("###ZARF_CONST_IMAGE_VERSION###", "dev")
    text = text.replace("###ZARF_PKG_TMPL_IMAGE_VERSION###", "dev")

    def repl(m):
        var = m.group(1)
        val = (
            overrides[var.lower()]
            if var.lower() in overrides
            else defaults.get(var, "")
        )
        return str(val if val is not None else "")

    return re.sub(r"###ZARF_VAR_([A-Z0-9_]+)###", repl, text)


def check_ui(api_overrides=None):
    api_overrides = api_overrides or {}
    vals = yaml.safe_load((ROOT / "packages/ui/chart/values.yaml").read_text())
    for extra, expected in [
        ((), "Always"),
        (("--set", "image.pullPolicy=Never"), "Never"),
    ]:
        raw, docs = render(
            UI_CHART, release="cowabunga-ui", namespace="cowabunga", extra=extra
        )
        assert (
            "test-key" not in raw
            and "keycloak" not in raw.lower()
            and "sso-client" not in raw
        )
        dep = find_kind(docs, "Deployment")[0]
        svc = find_kind(docs, "Service")[0]
        c, env, _ = container_env(dep)
        assert c["imagePullPolicy"] == expected
        port = c["ports"][0]["containerPort"]
        assert svc["spec"]["ports"][0]["port"] == port
        assert svc["spec"]["ports"][0]["targetPort"] == port
        assert env["COWABUNGA_UI_BIND"]["value"] == f"0.0.0.0:{port}"
        assert_secret_env_only(c["env"], "OPENAI_API_KEY")
        assert c["livenessProbe"]["httpGet"]["path"] == "/healthz"
        assert c["readinessProbe"]["httpGet"]["path"] == "/healthz"
        assert svc["metadata"]["annotations"]["zarf.dev/connect-url"] == "/"

    defaults = zarf_defaults("packages/ui/zarf.yaml")
    tmpl_text = (ROOT / "packages/ui/values/upstream-values.yaml").read_text()
    sub = substitute_zarf(tmpl_text, defaults, api_overrides)
    with tempfile.NamedTemporaryFile("w", suffix=".yaml", delete=False) as fh:
        fh.write(sub)
        tmp = Path(fh.name)
    try:
        raw, docs = render(
            UI_CHART,
            release="cowabunga-ui",
            namespace="cowabunga",
            extra=("-f", str(tmp)),
        )
    finally:
        tmp.unlink(missing_ok=True)
    assert "test-key" not in raw and "###ZARF_" not in raw
    dep = find_kind(docs, "Deployment")[0]
    c, env, _ = container_env(dep)
    ref = assert_secret_env_only(c["env"], "OPENAI_API_KEY")
    assert ref["name"] == vals["auth"]["existingSecret"]
    assert ref["key"] == vals["auth"]["secretKey"]
    expected_model = api_overrides.get("model", vals["env"][1]["value"])
    assert env["DEFAULT_MODEL"]["value"] == expected_model
    return env["DEFAULT_MODEL"]["value"]


def render_api(extra=()):
    raw, docs = render(
        API_CHART, release="cowabunga", namespace="cowabungaai", extra=extra
    )
    dep = next(
        d
        for d in find_kind(docs, "Deployment")
        if d["metadata"]["name"] == "cowabunga-api"
    )
    job = find_kind(docs, "Job")[0]
    svc = find_kind(docs, "Service")[0]
    pvcs = find_kind(docs, "PersistentVolumeClaim")
    c, env, env_list = container_env(dep)
    assert (
        "openai-model-gateway" not in raw
        and "test-key" not in raw
        and "###ZARF_" not in raw
    )
    ref = assert_secret_env_only(c["env"], "COWABUNGA_API_KEY")
    assert ref == {"name": "api-auth", "key": "token", "optional": False}, ref
    assert env["COWABUNGA_DEV_MODE"]["value"] == "0"
    assert env.get("COWABUNGA_ALLOW_INMEMORY", {}).get("value") != "1"
    assert (
        env["TURSO_URL"]["value"] == "/data/cowabunga.db"
        and "://" not in env["TURSO_URL"]["value"]
    )
    assert c["livenessProbe"]["httpGet"]["path"] == "/healthz"
    assert c["readinessProbe"]["httpGet"]["path"] == "/ready"
    assert svc["metadata"]["annotations"]["zarf.dev/connect-url"] == "/healthz"
    assert (
        dep["spec"]["replicas"] == 1 and dep["spec"]["strategy"]["type"] == "Recreate"
    )
    return docs, dep, job, c, pvcs, env, env_list


def check_migration_hook(docs, dep, job, pvcs):
    ann = job["metadata"].get("annotations") or {}
    hook = ann.get("helm.sh/hook", "")
    assert (
        "pre-install" in hook and "pre-upgrade" in hook
    ), f"migration Job missing helm hooks: {ann}"
    assert "before-hook-creation" in ann.get("helm.sh/hook-delete-policy", ""), ann
    assert ann.get(
        "helm.sh/hook-weight"
    ), f"missing hook-weight on migration Job: {ann}"
    job_weight = int(ann["helm.sh/hook-weight"])

    data_pvc = next(p for p in pvcs if p["metadata"]["name"] == "cowabunga-api-data")
    pvc_ann = data_pvc["metadata"].get("annotations") or {}
    assert (
        pvc_ann.get("helm.sh/hook") == "pre-install"
    ), f"data PVC must be pre-install only hook: {pvc_ann}"
    assert int(pvc_ann["helm.sh/hook-weight"]) < job_weight, (pvc_ann, ann)

    dm = {m["mountPath"]: m["name"] for m in container_env(dep)[0]["volumeMounts"]}
    mc = job["spec"]["template"]["spec"]["containers"][0]
    mm = {m["mountPath"]: m["name"] for m in mc["volumeMounts"]}
    assert "/data" in dm and "/data" in mm
    dv = {v["name"]: v for v in dep["spec"]["template"]["spec"]["volumes"]}
    mv = {v["name"]: v for v in job["spec"]["template"]["spec"]["volumes"]}
    d_vol, m_vol = dv[dm["/data"]], mv[mm["/data"]]
    assert "emptyDir" not in d_vol and "emptyDir" not in m_vol
    d_claim = d_vol["persistentVolumeClaim"]["claimName"]
    m_claim = m_vol["persistentVolumeClaim"]["claimName"]
    assert d_claim == m_claim == data_pvc["metadata"]["name"] == "cowabunga-api-data"

    common_z = yaml.safe_load((ROOT / "packages/api/common/zarf.yaml").read_text())
    after = common_z["components"][0]["actions"]["onDeploy"]["after"]
    waits = [step["wait"]["cluster"] for step in after if "wait" in step]
    for w in waits:
        assert w["kind"] != "Job", f"Zarf must not wait on Helm hook Job: {w}"
    assert any(
        w["kind"] == "Deployment"
        and w["name"] == "cowabunga-api"
        and w["namespace"] == "cowabungaai"
        and w["condition"] == "Available"
        for w in waits
    ), f"missing cowabunga-api Deployment Available wait: {waits}"


def model_service_index():
    services = {}
    for pkg_name in ("llama-cpp-python", "vllm"):
        zarf = yaml.safe_load((ROOT / f"packages/{pkg_name}/zarf.yaml").read_text())
        chart_info = None
        for comp in zarf.get("components") or []:
            for ch in comp.get("charts") or []:
                if ch.get("localPath"):
                    chart_info = ch
                    break
            if chart_info:
                break
        assert chart_info, f"no local chart in {pkg_name} zarf.yaml"
        zcfg_path = ROOT / f"packages/{pkg_name}/zarf-config.yaml"
        create_set = {}
        if zcfg_path.exists():
            zcfg = yaml.safe_load(zcfg_path.read_text()) or {}
            create_set = ((zcfg.get("package") or {}).get("create") or {}).get(
                "set"
            ) or {}
        release_name = chart_info.get("releaseName") or chart_info["name"]
        release_name = release_name.replace(
            "###ZARF_PKG_TMPL_NAME_OVERRIDE###",
            str(create_set.get("name_override", pkg_name)),
        )
        release_name = re.sub(r"###ZARF_[A-Z_]+###", pkg_name, release_name)
        namespace = chart_info["namespace"]
        chart_dir = (ROOT / f"packages/{pkg_name}" / chart_info["localPath"]).resolve()
        _, docs = render(str(chart_dir), release=release_name, namespace=namespace)
        for s in find_kind(docs, "Service"):
            services[(s["metadata"]["name"], s["metadata"]["namespace"])] = [
                (p.get("port"), p.get("name")) for p in s["spec"]["ports"]
            ]
    return services


def check_bundles(services):
    defaults_api = zarf_defaults("packages/api/zarf.yaml")
    tmpl_api = (ROOT / "packages/api/values/upstream-values.yaml").read_text()

    for uds_path in sorted(ROOT.glob("bundles/*/*/uds-config.yaml")):
        doc = yaml.safe_load(uds_path.read_text())
        variables = doc["variables"]
        api_ov = variables["cowabunga-api"]
        ui_ov = variables["cowabunga-ui"]

        assert "grpc_models" in api_ov and "grpcModels" not in api_ov, uds_path
        sub_api = substitute_zarf(tmpl_api, defaults_api, api_ov)
        with tempfile.NamedTemporaryFile("w", suffix=".yaml", delete=False) as fh:
            fh.write(sub_api)
            tmp = Path(fh.name)
        try:
            docs, dep, job, _c, pvcs, env, _ = render_api(extra=("-f", str(tmp)))
        finally:
            tmp.unlink(missing_ok=True)
        check_migration_hook(docs, dep, job, pvcs)

        assert (
            "COWABUNGA_MODEL_BASE_URL" not in env
        ), f"unexpected HTTP base URL env in gRPC bundle {uds_path}"
        assert "COWABUNGA_GRPC_MODELS" in env
        grpc_value = env["COWABUNGA_GRPC_MODELS"]["value"]
        pairs = {}
        for item in grpc_value.split(","):
            name, uri = item.split("=", 1)
            assert uri.startswith(
                ("http://", "https://")
            ), f"non-URI gRPC endpoint in {uds_path}: {uri}"
            u = urlsplit(uri)
            assert (
                u.hostname and u.port
            ), f"endpoint missing host/port in {uds_path}: {uri}"
            pairs[name] = u
            matched = None
            for (sname, sns), ports in services.items():
                candidates = {
                    sname,
                    f"{sname}.{sns}",
                    f"{sname}.{sns}.svc.cluster.local",
                }
                if u.hostname in candidates:
                    matched = ports
                    break
            assert (
                matched is not None
            ), f"no rendered Service {u.hostname} found for {uds_path} (have {list(services)})"
            assert any(
                port == u.port for port, _ in matched
            ), f"port {u.port} not exposed by rendered Service for {uri}: {matched}"

        ui_model = check_ui({"model": ui_ov["model"]})
        assert api_ov["model"] == ui_ov["model"] == ui_model
        assert env["COWABUNGA_MODEL"]["value"] == api_ov["model"]
        assert (
            api_ov["model"] in pairs
        ), f"COWABUNGA_MODEL {api_ov['model']} not in gRPC map keys {list(pairs)}"


def check_api_values_files():
    vals = yaml.safe_load((ROOT / "packages/api/chart/values.yaml").read_text())
    base_keys = sorted(e["name"] for e in vals["api"]["env"])
    defaults_api = zarf_defaults("packages/api/zarf.yaml")
    for rel in ["values/upstream-values.yaml", "values/registry1-values.yaml"]:
        text = (ROOT / "packages/api" / rel).read_text()
        sub = substitute_zarf(text, defaults_api, {})
        docs_yaml = yaml.safe_load(sub)
        keys = sorted(e["name"] for e in docs_yaml["api"]["env"])
        assert (
            keys == base_keys
        ), f"{rel} api.env keys {keys} differ from values.yaml {base_keys}"
        assert (
            "COWABUNGA_MODEL_BASE_URL" not in keys
            and "COWABUNGA_GRPC_MODELS" not in keys
        )
        with tempfile.NamedTemporaryFile("w", suffix=".yaml", delete=False) as fh:
            fh.write(sub)
            tmp = Path(fh.name)
        try:
            render_api(extra=("-f", str(tmp)))
        finally:
            tmp.unlink(missing_ok=True)

    override_cases = [
        {
            "model_base_url": "http://model-http-override:8080/v1",
            "grpc_models": "Custom-GRPC=http://custom-grpc:50051",
        },
        {"model_base_url": "http://model-http-only:9000/v1", "grpc_models": ""},
        {"model_base_url": "", "grpc_models": "Solo-GRPC=http://solo-grpc:50051"},
    ]
    for rel in ["values/upstream-values.yaml", "values/registry1-values.yaml"]:
        text = (ROOT / "packages/api" / rel).read_text()
        for ov in override_cases:
            sub = substitute_zarf(text, defaults_api, ov)
            assert "###ZARF_" not in sub, f"{rel} left unsubstituted Zarf tokens"
            with tempfile.NamedTemporaryFile("w", suffix=".yaml", delete=False) as fh:
                fh.write(sub)
                tmp = Path(fh.name)
            try:
                rendered = render_api(extra=("-f", str(tmp)))
            finally:
                tmp.unlink(missing_ok=True)
            env_list = rendered[6]
            for env_name, ov_key in (
                ("COWABUNGA_MODEL_BASE_URL", "model_base_url"),
                ("COWABUNGA_GRPC_MODELS", "grpc_models"),
            ):
                matches = [e for e in env_list if e.get("name") == env_name]
                if ov[ov_key]:
                    assert (
                        len(matches) == 1
                    ), f"{rel} override {ov_key}: expected exactly 1 {env_name}, got {len(matches)}"
                    assert (
                        matches[0].get("value") == ov[ov_key]
                    ), f"{rel} {env_name} value {matches[0].get('value')!r} != {ov[ov_key]!r}"
                else:
                    assert (
                        matches == []
                    ), f"{rel} empty {ov_key} must omit {env_name}, got {matches}"

    render_api()
    _docs, _dep, _job, _c, _pvcs, env, _ = render_api(
        extra=("--set", "api.modelBaseUrl=http://model-http:8080/v1")
    )
    assert env["COWABUNGA_MODEL_BASE_URL"]["value"] == "http://model-http:8080/v1"


def check_readme_and_makefile():
    zarf = yaml.safe_load((ROOT / "packages/api/zarf.yaml").read_text())
    pkg_name = zarf["metadata"]["name"]
    assert pkg_name == "cowabunga-api"

    readme = (ROOT / "packages/api/README.md").read_text()
    vals = yaml.safe_load((ROOT / "packages/api/chart/values.yaml").read_text())
    sname = vals["api"]["auth"]["existingSecret"]
    skey = vals["api"]["auth"]["secretKey"]

    deploy_lines = [
        item_doc.strip()
        for item_doc in readme.splitlines()
        if "zarf package deploy" in item_doc
    ]
    assert deploy_lines, "no zarf package deploy commands in API README"
    for line in deploy_lines:
        m = re.search(r"zarf package deploy\s+(\S+)", line)
        assert m, line
        glob_arg = m.group(1)
        assert glob_arg.startswith(
            f"packages/api/zarf-package-{pkg_name}-"
        ) and glob_arg.endswith(".tar.zst"), (line, glob_arg)
        assert "leapfrogai" not in line.lower()
    reg_build = [
        item_doc
        for item_doc in readme.splitlines()
        if "make build-api" in item_doc and "FLAVOR=registry1" in item_doc
    ]
    reg_deploy = [item_doc for item_doc in deploy_lines if "registry1" in item_doc]
    assert (
        reg_build and reg_deploy
    ), "registry1 flavor missing on README build or deploy lines"

    assert f"secret generic {sname} --from-literal={skey}=" in readme
    assert (
        "cowabungaai" in readme
        and "--dry-run=client -o yaml | kubectl apply -f -" in readme
    )
    assert (
        "MODEL_BASE_URL" in readme
        and "GRPC_MODELS" in readme
        and "COWABUNGA_GRPC_MODELS" in readme
    )

    makefile = (ROOT / "Makefile").read_text()
    block = makefile.split("silent-deploy-api-package:\n", 1)[1].split("\n\n", 1)[0]
    m = re.search(r"packages/api/zarf-package-\S+\.tar\.zst", block)
    assert m, "no archive pattern in Makefile silent-deploy-api-package"
    pat = m.group(0)
    assert (
        pat.startswith(f"packages/api/zarf-package-{pkg_name}-")
        and "${LOCAL_VERSION}" in pat
        and "*" in pat
    ), pat


def self_test_negative_gate():
    for key in ("OPENAI_API_KEY", "COWABUNGA_API_KEY"):
        bad_env = [{"name": key, "value": "test-key"}]
        try:
            assert_secret_env_only(bad_env, key)
        except AssertionError:
            continue
        raise AssertionError(
            f"self-test: plain value {key} unexpectedly passed secret gate"
        )


def main():
    self_test_negative_gate()
    check_api_values_files()
    docs, dep, job, _c, pvcs, _env, _ = render_api()
    check_migration_hook(docs, dep, job, pvcs)
    default_ui_model = check_ui()
    assert default_ui_model == "ThinkingCap-Qwen4-35B-A3B-Q4_K_M"
    services = model_service_index()
    check_bundles(services)
    check_readme_and_makefile()
    print("chart-model-and-packaging checks: ALL PASSED")


if __name__ == "__main__":
    sys.exit(main())
