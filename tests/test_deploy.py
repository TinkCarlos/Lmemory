"""The deployment files (Compose, Kubernetes, systemd) start the same server with flags it has, probe the endpoint it
serves, and keep the vault read-only."""

from __future__ import annotations

import configparser
import re
import shlex
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]
SERVER = (REPO / "src/mcp.rs").read_text(encoding="utf-8")
CLI_MCP = SERVER.split("pub fn cli_mcp", 1)[1].split("let is_http =", 1)[0]
FLAGS = set(re.findall(r'"(--[a-z-]+)"', CLI_MCP))


def _flags(args: list[str]) -> set[str]:
    return {a for a in args if a.startswith("--")}


def test_server_flags_used_by_every_deployment_exist():
    compose = (REPO / "deploy/docker-compose.yml").read_text(encoding="utf-8")
    kube = (REPO / "deploy/kubernetes/lmemory.yaml").read_text(encoding="utf-8")
    unit = (REPO / "deploy/systemd/lmemory.service").read_text(encoding="utf-8")
    used = set(re.findall(r'"(--[a-z-]+)"', compose + kube))
    used |= {a for a in shlex.split(unit.split("ExecStart=", 1)[1].split("\nRestart", 1)[0].replace("\\\n", " "))
             if a.startswith("--")}
    assert used and used <= FLAGS, used - FLAGS
    assert "/healthz" in SERVER and "/metrics" in SERVER


def test_systemd_unit_is_hardened_and_reads_the_vault_only():
    cp = configparser.ConfigParser(strict=False, interpolation=None)
    cp.optionxform = str
    cp.read_string((REPO / "deploy/systemd/lmemory.service").read_text(encoding="utf-8"))
    svc = cp["Service"]
    assert svc["User"] == "lmemory" and svc["NoNewPrivileges"] == "yes" and svc["ProtectSystem"] == "strict"
    assert "/srv/lmemory" in svc["ReadOnlyPaths"] and svc["Restart"] == "on-failure"
    assert shlex.split(svc["ExecStart"])[:3] == ["/usr/local/bin/lmemory", "mcp", "--http"]
    assert "--bank-token" in svc["ExecStart"]


def test_kubernetes_manifest_shape():
    yaml = pytest.importorskip("yaml")
    docs = list(yaml.safe_load_all((REPO / "deploy/kubernetes/lmemory.yaml").read_text(encoding="utf-8")))
    kinds = {d["kind"]: d for d in docs}
    assert set(kinds) == {"Deployment", "Service"}
    pod = kinds["Deployment"]["spec"]["template"]["spec"]
    server = next(c for c in pod["containers"] if c["name"] == "lmemory")
    assert server["command"][:3] == ["/usr/local/bin/lmemory", "mcp", "--http"]
    assert server["readinessProbe"]["httpGet"]["path"] == "/healthz"
    assert all(m.get("readOnly") for m in server["volumeMounts"] if m["mountPath"] == "/vault")
    assert server["securityContext"]["readOnlyRootFilesystem"] is True and pod["securityContext"]["runAsNonRoot"]
    assert _flags(server["args"]) <= FLAGS and "--bank-token" in server["args"]
    banks = [a.split("=", 1)[0] for a in server["args"][1::2] if "=" in a and a.startswith(("team", "ops"))]
    assert set(banks) == {"team", "ops"}
    assert kinds["Service"]["spec"]["selector"] == kinds["Deployment"]["spec"]["selector"]["matchLabels"]


def test_release_npm_requires_verified_assets_but_tolerates_a_native_failure():
    import yaml

    jobs = yaml.safe_load((REPO / ".github/workflows/release.yml").read_text(encoding="utf-8"))["jobs"]
    publish = jobs["publish-npm"]
    assert publish["needs"] == "pack"
    assert publish["if"] == "${{ !cancelled() && needs.pack.result == 'success' }}"
    package = jobs["package"]
    assert not package.get("needs")
    checks = [step.get("run", "") for step in package["steps"]]
    assert any("CHANGELOG.md" in run and "TAG" in run for run in checks)
    assert any("release_pack.sh" in run and "--npm-only" in run for run in checks)
    assert jobs["native"]["strategy"]["fail-fast"] is False
    assert "darwin-x64" in {entry["target"] for entry in jobs["native"]["strategy"]["matrix"]["include"]}
    assert not jobs["native"].get("continue-on-error")
    assert set(jobs["pack"]["needs"]) == {"package", "native"}
    assert jobs["pack"]["if"] == "${{ !cancelled() && needs.package.result == 'success' }}"
