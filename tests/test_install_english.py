"""English installs have English names end to end; the install is light and says what it changes; uninstall takes
the Claude Code plugin out; `lmemory doctor` gives one verdict. Chinese and default-layout vaults keep working."""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]
SCRIPTS = REPO / "skill/lmemory/scripts"
BOOT = REPO / "scripts/bootstrap.py"
sys.path.insert(0, str(SCRIPTS))
sys.path.insert(0, str(REPO / "scripts"))
import zones  # noqa: E402

CJK = re.compile(r"[　-〿一-鿿！-／：-＠]")
POSIX = pytest.mark.skipif(os.name == "nt", reason="POSIX install scripts")


def _english_vault(tmp: Path) -> Path:
    vault = tmp / "vault"
    zones.lay_out(REPO / "template", vault, alias_sample=SCRIPTS / "canonical_sources.psv")
    return vault


def test_english_layout_has_no_chinese_paths_and_its_links_and_alias_table_resolve(tmp_path):
    v = _english_vault(tmp_path)
    files = [p.relative_to(v).as_posix() for p in v.rglob("*") if p.is_file()]
    assert files and not [f for f in files if CJK.search(f)]
    assert zones.lang(v) == "en" and zones.real(v, "05 时间日志/会话摘录") == "05 Journal/Sessions"
    for p in v.rglob("*.md"):
        assert not CJK.search(p.read_text(encoding="utf-8").replace("｜", "")), p  # links rewritten too
    rows = [ln.split("|") for ln in (v / "90 System/canonical_sources.psv").read_text(encoding="utf-8").splitlines()
            if ln and not ln.startswith("#")]
    for row in rows:
        assert (v / row[2]).is_file(), row  # every alias points at a page that exists under its English name
        assert not CJK.search(row[1])
    assert zones.lay_out(REPO / "template", v) == []  # re-running adds nothing, overwrites nothing


def test_a_default_layout_vault_is_untouched_by_the_english_table(tmp_path):
    v = tmp_path / "v"
    shutil.copytree(REPO / "template", v)
    assert zones.lang(v) == "zh" and zones.real(v, "90 系统文件") == "90 系统文件"
    import bootstrap as bs

    assert bs.layout_for(v, "en") is None  # an English user's vault that already uses the default names keeps them
    assert bs.layout_for(tmp_path / "new", "en") == zones.EN_TABLE
    assert bs.layout_for(tmp_path / "new", "zh") is None


@POSIX
@pytest.mark.parametrize("sh_only", ["0", "1"])
def test_router_status_and_search_on_an_english_vault_are_english(tmp_path, sh_only):
    v = _english_vault(tmp_path)
    env = {**os.environ, "OBSIDIAN_VAULT": str(v), "LMEMORY_SH_ONLY": sh_only, "LMEMORY_NO_QUERY_LOG": "1",
           "LMEMORY_CACHE_DIR": str(tmp_path / "cache"), "HOME": str(tmp_path), "XDG_CONFIG_HOME": str(tmp_path / "cfg"),
           # CI 的区域设置：BSD awk 在 UTF-8 下按排序规则比较汉字，路径换算曾因此选错一行
           "LANG": "en_US.UTF-8", "LC_ALL": "en_US.UTF-8"}
    env.pop("LMEMORY_MAP", None)

    def route(*a: str) -> str:
        return subprocess.run(["/bin/sh", str(SCRIPTS / "route_knowledge.sh"), *a], env=env, capture_output=True,
                              text=True, timeout=60).stdout

    status = route("status")
    assert f"source: {v}/Home.md" in status and "90 System/Automation/Model key.md" in status
    assert not CJK.search(status), status
    hit = route("search", "home")
    assert "canonical_id: Q01" in hit and f"{v}/Home.md" in hit and not CJK.search(hit)


def test_language_order_flag_then_locale_then_system(monkeypatch):
    import bootstrap as bs

    for k in ("LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"):
        monkeypatch.delenv(k, raising=False)
    monkeypatch.setattr(bs.platform, "system", lambda: "Darwin")
    monkeypatch.setattr(bs.subprocess, "run", lambda *a, **k: subprocess.CompletedProcess(a, 0, '(\n    "zh-Hans-CN"\n)', ""))
    assert bs.system_lang() == "zh"  # nothing in the environment: the Mac's language
    monkeypatch.setenv("LANG", "en_US.UTF-8")
    assert bs.system_lang() == "en"  # an English terminal on a Chinese Mac gets English
    monkeypatch.setenv("LC_ALL", "zh_CN.UTF-8")
    assert bs.system_lang() == "zh"  # LC_ALL outranks LANG
    monkeypatch.setenv("LC_ALL", "C")
    assert bs.system_lang() == "en"  # C says nothing; LANG decides


def test_obsidian_opens_only_for_a_person_at_a_terminal(monkeypatch):
    import bootstrap as bs

    ns = lambda **k: bs.argparse.Namespace(**{"open": False, "no_open": False, **k})  # noqa: E731
    monkeypatch.setattr(bs, "interactive", lambda: False)
    assert not bs.should_open(ns())  # run by an agent: never
    assert bs.should_open(ns(open=True))
    monkeypatch.setattr(bs, "interactive", lambda: True)
    assert bs.should_open(ns()) and not bs.should_open(ns(no_open=True))


def _env(tmp: Path) -> dict:
    home = tmp / "home"
    home.mkdir(exist_ok=True)
    env = {k: v for k, v in os.environ.items() if not k.endswith(("_API_KEY", "_BASE_URL", "_MODEL"))}
    env.update({"HOME": str(home), "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "LANG": "en_US.UTF-8",
                "LC_ALL": "en_US.UTF-8", "LMEMORY_KEYS_ENV": str(tmp / "keys.env"), "LMEMORY_WRITER": "/nonexistent/grok",
                "LMEMORY_SKIP_LAUNCHD": "1", "LMEMORY_SKIP_TIMER": "1", "LMEMORY_NO_PROMPT": "1",
                "LMEMORY_STATE_DIR": str(tmp / "state"), "XDG_CONFIG_HOME": str(home / ".config"),
                "APPDATA": str(home / "AppData"), "LMEMORY_NO_QUERY_LOG": "1"})
    # LMEMORY_VAULT_FILE 也去掉：记下的库落在这个测试自己的 HOME 里（conftest 那份是全体测试共用的）
    for k in ("OBSIDIAN_VAULT", "LMEMORY_VAULT", "LMEMORY_VAULT_FILE", "LMEMORY_SKILL_HOME", "LMEMORY_CURSOR_RULE",
              "LMEMORY_ASK_RULE", "LMEMORY_LEARN_CLI"):
        env.pop(k, None)
    return env


def _boot(env: dict, *args: str) -> tuple[subprocess.CompletedProcess, dict]:
    res = subprocess.run([sys.executable, str(BOOT), "--no-open", *args], env=env, capture_output=True, text=True,
                         timeout=600)
    last = res.stdout.strip().splitlines()[-1] if res.stdout.strip() else "{}"
    return res, (json.loads(last) if last.startswith("{") else {})


@POSIX
def test_english_install_writes_no_chinese_path_or_line_and_the_lamp_tells_the_truth(tmp_path):
    env = _env(tmp_path)
    res, out = _boot(env, "--lang", "en")
    assert res.returncode == 0, res.stdout[-1500:] + res.stderr[-1500:]
    vault = Path(out["vault"])
    assert vault.name == "Lmemory Vault" and (vault / zones.ZONES_FILE).is_file()
    made = [p.relative_to(vault).as_posix() for p in vault.rglob("*") if p.is_file()]
    assert not [f for f in made if CJK.search(f)]
    printed = "\n".join(ln for ln in res.stdout.splitlines() if not ln.startswith("{"))
    assert not CJK.search(printed), [ln for ln in printed.splitlines() if CJK.search(ln)]
    # what still holds a change of mind with no model, and what does not, not just the gap
    assert "Without a model" in printed and "lmemory_correct" in printed and "leave the older page first" in printed
    assert "scripts/lmemory doctor" in printed and "uninstall.sh" in printed
    health = (vault / "90 System/Automation/Daily health.md").read_text(encoding="utf-8")
    assert "lamp: unused" in health  # no nightly job was installed, so it is not shown as running


@POSIX
def test_minimal_install_only_looks_up(tmp_path):
    env = _env(tmp_path)
    res, out = _boot(env, "--lang", "en", "--minimal")
    assert res.returncode == 0, res.stderr[-1500:]
    home = tmp_path / "home"
    assert out["mcp"] == [] and out["hooks"] == [] and out["imported"] == 0 and out["timer"] is False
    assert not (home / ".cursor").exists()  # no Cursor rules unless Cursor is named
    assert (home / ".agents/skills/lmemory/scripts/route_knowledge.sh").is_file()
    assert "Minimal install" in res.stdout and "keeps up by itself" not in res.stdout


@POSIX
def test_minimal_upgrade_keeps_prior_capture_and_writer_configuration(tmp_path):
    env = _env(tmp_path)
    env.pop("LMEMORY_NO_MCP", None)
    env.pop("LMEMORY_NO_HOOKS", None)
    home = tmp_path / "home"
    codex = home / ".codex"
    codex.mkdir()
    config = codex / "config.toml"
    config.write_text("# existing configuration\n", encoding="utf-8")
    env["CODEX_HOME"] = str(codex)
    state = Path(env["LMEMORY_STATE_DIR"])
    state.mkdir()
    consent = state / "import.json"
    consent.write_text('{"consent": true}\n', encoding="utf-8")
    original_vault = _english_vault(tmp_path)
    config_vault = home / ".config/lmemory/vault"
    config_vault.parent.mkdir(parents=True)
    config_vault.write_text(str(original_vault) + "\n", encoding="utf-8")
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    command = fake_bin / "codex"
    log = tmp_path / "codex-args"
    command.write_text(f"#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{log}'\n", encoding="utf-8")
    command.chmod(0o755)
    env["PATH"] = f"{fake_bin}:{env['PATH']}"
    keys = Path(env["LMEMORY_KEYS_ENV"])
    keys.write_text("# existing writer values\n", encoding="utf-8")
    selected_vault = tmp_path / "lookup only"
    res, out = _boot(env, "--lang", "en", "--minimal", "--apps", "codex", "--timer",
                     "--vault", str(selected_vault))
    assert res.returncode == 0, res.stderr
    assert out["mcp"] == ["codex"]
    assert out["hooks"] == [] and out["model"] is None and out["timer"] is False
    assert "key wire:" not in res.stdout
    assert not (codex / "hooks.json").exists()
    assert consent.read_text(encoding="utf-8") == '{"consent": true}\n'
    assert keys.read_text(encoding="utf-8") == "# existing writer values\n"
    assert config_vault.read_text(encoding="utf-8") == str(original_vault) + "\n"
    assert not log.exists()  # no destructive CLI remove/add
    raw = config.read_text(encoding="utf-8")
    assert raw.startswith("# existing configuration") and raw.count("[mcp_servers.lmemory]") == 1
    args = json.loads(re.search(r"(?m)^args = (.*)$", raw).group(1))
    assert args == [str(home / ".agents/skills/lmemory/scripts/mcp_server.py"), "--vault", str(selected_vault.resolve())]
    assert json.loads(re.search(r"(?m)^LMEMORY_STATE_DIR = (.*)$", raw).group(1)) == str(state.resolve())


@POSIX
def test_explicit_upstream_vault_uses_its_custom_layout(tmp_path):
    vault = _english_vault(tmp_path)
    current = vault / zones.ZONES_FILE
    legacy = vault / zones.LEGACY_ZONES_FILE
    current.rename(legacy)
    layout = legacy.read_bytes()
    mapped = zones.path(vault, "90 系统文件/canonical_sources.psv")
    aliases = mapped.read_bytes()
    assert zones.lang(vault) == "en" and not current.exists()
    elsewhere = tmp_path / "other-zones.psv"
    elsewhere.write_text("90 系统文件|Unrelated\n", encoding="utf-8")
    env = {**_env(tmp_path), "LMEMORY_ZONES": str(elsewhere)}
    res, out = _boot(env, "--lang", "en", "--minimal", "--vault", str(vault))
    assert res.returncode == 0, res.stderr
    assert out["state"] == "ours"
    assert legacy.read_bytes() == current.read_bytes() == layout
    assert mapped.read_bytes() == aliases
    assert not (vault / "90 系统文件").exists()
    assert not (vault / "Unrelated").exists()


@POSIX
def test_install_rejects_an_upstream_layout_that_escapes_the_vault(tmp_path):
    vault = tmp_path / "test vault"
    vault.mkdir()
    layout = vault / zones.LEGACY_ZONES_FILE
    layout.write_text("90 系统文件|../outside\n", encoding="utf-8")
    res, _ = _boot(_env(tmp_path), "--minimal", "--vault", str(vault))
    assert res.returncode == 1
    assert "outside the memory folder" in res.stderr
    assert list(vault.iterdir()) == [layout]
    assert not (tmp_path / "outside").exists()


@POSIX
def test_install_uses_the_resolved_layout_target(tmp_path):
    vault = tmp_path / "vault"
    vault.mkdir()
    outside = tmp_path / "outside"
    (outside / "child").mkdir(parents=True)
    (outside / "back").symlink_to(vault, target_is_directory=True)
    (vault / "bridge").symlink_to(outside / "child", target_is_directory=True)
    (vault / zones.LEGACY_ZONES_FILE).write_text(
        "90 系统文件|bridge/../unused/../back/System\n", encoding="utf-8"
    )
    res, _ = _boot(_env(tmp_path), "--lang", "zh", "--minimal", "--vault", str(vault))
    assert res.returncode == 0, res.stderr
    assert (vault / "System/自动化/日更健康.md").is_file()
    assert not (outside / "unused").exists()


@POSIX
def test_install_rejects_a_default_layout_symlink_outside_the_vault(tmp_path):
    vault = tmp_path / "vault"
    vault.mkdir()
    outside = tmp_path / "outside"
    outside.mkdir()
    link = vault / "90 系统文件"
    link.symlink_to(outside, target_is_directory=True)
    res, _ = _boot(_env(tmp_path), "--lang", "zh", "--minimal", "--vault", str(vault))
    assert res.returncode == 1
    assert "outside the memory folder" in res.stderr
    assert list(vault.iterdir()) == [link]
    assert not list(outside.iterdir())


@POSIX
def test_dry_run_lists_every_file_and_setting_and_changes_nothing(tmp_path):
    env = _env(tmp_path)
    vault = tmp_path / "v"
    res, _ = _boot(env, "--lang", "en", "--vault", str(vault), "--dry-run")
    assert res.returncode == 0 and not vault.exists() and not (tmp_path / "home/.agents").exists()
    for want in ("Home.md", "lmemory-zones.psv", ".agents/skills/lmemory", ".cursor/rules/lmemory.mdc",
                 "where the vault is", "Daily health.md", "session import:", "nightly job:", "open in Obsidian:"):
        assert want in res.stdout, want


def _fake_claude(tmp: Path) -> Path:
    """A `claude` that has the plugin and a folder marketplace, and logs what it is asked."""
    bin_ = tmp / "bin"
    bin_.mkdir()
    log = tmp / "claude.log"
    (bin_ / "claude").write_text(
        "#!/bin/sh\n"
        f"echo \"$*\" >> '{log}'\n"
        "case \"$*\" in\n"
        "  'plugin list --json') echo '[{\"id\": \"lmemory@lmemory\", \"enabled\": true}]' ;;\n"
        "  'plugin marketplace list --json') echo '[{\"name\": \"lmemory\", \"source\": \"directory\", \"path\": \"/x\"},"
        " {\"name\": \"other\", \"source\": \"github\"}]' ;;\n"
        "esac\n", encoding="utf-8")
    (bin_ / "claude").chmod(0o755)
    return log


@POSIX
def test_uninstall_takes_out_the_plugin_and_the_folder_marketplace(tmp_path):
    log = _fake_claude(tmp_path)
    env = {**_env(tmp_path), "PATH": f"{tmp_path / 'bin'}:/usr/bin:/bin:/usr/sbin:/sbin"}
    env.pop("LMEMORY_NO_MCP", None)  # conftest turns app wiring off; this HOME is a throwaway one
    res = subprocess.run(["/bin/sh", str(REPO / "scripts/uninstall.sh"), "--dry-run"], env=env, capture_output=True,
                         text=True, timeout=120)
    assert res.returncode == 0 and "would: claude plugin uninstall lmemory@lmemory" in res.stdout
    assert "plugin uninstall" not in log.read_text(encoding="utf-8")
    res = subprocess.run(["/bin/sh", str(REPO / "scripts/uninstall.sh")], env=env, capture_output=True, text=True,
                         timeout=120)
    calls = log.read_text(encoding="utf-8")
    assert res.returncode == 0 and "plugin uninstall lmemory@lmemory" in calls
    assert "plugin marketplace remove lmemory" in calls and "remove other" not in calls


def test_corrections_read_and_settle_english_candidates(tmp_path):
    import corrections

    folder = tmp_path / "Sessions"
    folder.mkdir()
    page = folder / "2026-11-09｜Correction candidates.md"
    page.write_text("# 2026-11-09 Correction candidates\n\n"
                    "- (14:05) from now on the demo app uses SQLite — project demo, session `claude:abcd1234`, "
                    "cue \"from now on\", pending the next distill\n", encoding="utf-8")
    got = corrections.pending(folder)
    [(key, cands)] = got.items()
    assert key == ("2026-11-09", "abcd1234") and cands[0]["said"].startswith("from now on the demo app uses SQLite")
    settled = corrections.settle(cands, ["- the demo app uses SQLite now (14:05)"])
    assert settled[0]["ok"]
    corrections.mark([{**settled[0], "link": "[[x]]"}])
    assert "verdict: holds → [[x]]" in page.read_text(encoding="utf-8")


@POSIX
def test_doctor_says_ok_or_names_the_fix(tmp_path):
    v = _english_vault(tmp_path)
    env = {**_env(tmp_path), "PYTHONPATH": str(REPO / "sdk"), "OBSIDIAN_VAULT": str(v)}

    def doctor() -> subprocess.CompletedProcess:
        return subprocess.run([sys.executable, "-m", "lmemory.cli", "doctor"], env=env, capture_output=True, text=True,
                              timeout=120)

    health = v / "90 System/Automation/Daily health.md"
    text = health.read_text(encoding="utf-8")
    assert "lamp: running" in text  # the template's default, with no nightly job installed in this HOME
    res = doctor()
    assert res.returncode == 1 and "verdict: NOT OK" in res.stdout and "lamp: unused" in res.stdout, res.stdout
    health.write_text(text.replace("lamp: running", "lamp: unused"), encoding="utf-8")  # what the installer sets
    res = doctor()
    assert res.returncode == 0 and "verdict: OK" in res.stdout, res.stdout + res.stderr
    assert "model: none" in res.stdout and "old answer" in res.stdout  # what is off without a key, and the consequence
    env["OBSIDIAN_VAULT"] = str(tmp_path / "missing")
    res = doctor()
    assert res.returncode == 1 and "verdict: NOT OK" in res.stdout and "Fix:" in res.stdout


@POSIX
def test_first_run_in_english_needs_no_ripgrep_and_prints_no_chinese(tmp_path):
    env = {**_env(tmp_path), "TMPDIR": str(tmp_path)}
    res = subprocess.run(["/bin/sh", str(REPO / "scripts/first_run.sh")], env=env, capture_output=True, text=True,
                         timeout=300)
    assert res.returncode == 0, res.stdout[-2000:] + res.stderr[-2000:]
    assert "ok status -> Home.md" in res.stdout and not CJK.search(res.stdout), res.stdout
    assert not list(tmp_path.glob("lmemory-first-run.*"))  # the throwaway copy is gone


def test_excerpt_receipt_is_english_in_an_english_vault(monkeypatch):
    import datetime as dt

    import import_sessions as imp

    e = {"turns": [{"ask": "q", "answer": "a", "ts": "2026-11-09T10:00:00+00:00"}], "day": dt.date(2026, 11, 9),
         "agent": "claude", "id": "abcd", "project": "demo", "title": "Pick a database", "first_key": "k"}
    monkeypatch.setattr(imp, "PAGE_LANG", "en")
    assert "how: session excerpt (1 turns, not distilled yet): Pick a database" in imp.render(e)
    monkeypatch.setattr(imp, "PAGE_LANG", "zh")
    assert "how: 会话摘录（1 轮，还没提炼）" in imp.render(e)


def test_a_codex_folder_left_by_a_login_probe_is_not_a_codex_install(tmp_path, monkeypatch):
    import bootstrap as bs

    monkeypatch.setenv("CODEX_HOME", str(tmp_path / ".codex"))
    (tmp_path / ".codex/tmp/arg0").mkdir(parents=True)  # what probing the Codex app's login leaves behind
    assert not bs.codex_used().is_dir()
    (tmp_path / ".codex/config.toml").write_text("", encoding="utf-8")
    assert bs.codex_used() == tmp_path / ".codex"


@POSIX
def test_lmemory_vault_is_the_name_and_wins_over_obsidian_vault(tmp_path):
    a, b = _english_vault(tmp_path / "a"), tmp_path / "b"
    shutil.copytree(REPO / "template", b)
    env = {**os.environ, "LMEMORY_NO_QUERY_LOG": "1", "LMEMORY_CACHE_DIR": str(tmp_path / "cache"), "HOME": str(tmp_path),
           "XDG_CONFIG_HOME": str(tmp_path / "cfg"), "LMEMORY_VAULT_FILE": str(tmp_path / "none")}
    env.pop("OBSIDIAN_VAULT", None)
    router = ["/bin/sh", str(SCRIPTS / "route_knowledge.sh"), "status"]
    for sh_only in ("0", "1"):
        out = subprocess.run(router, env={**env, "LMEMORY_SH_ONLY": sh_only, "LMEMORY_VAULT": str(a)},
                             capture_output=True, text=True, timeout=60).stdout
        assert f"source: {a}/Home.md" in out  # the new name alone
        out = subprocess.run(router, env={**env, "LMEMORY_SH_ONLY": sh_only, "LMEMORY_VAULT": str(a), "OBSIDIAN_VAULT": str(b)},
                             capture_output=True, text=True, timeout=60).stdout
        assert f"source: {a}/Home.md" in out  # both set: LMEMORY_VAULT wins
        out = subprocess.run(router, env={**env, "LMEMORY_SH_ONLY": sh_only, "OBSIDIAN_VAULT": str(b)},
                             capture_output=True, text=True, timeout=60).stdout
        assert f"source: {b}/Agent第二大脑.md" in out  # the older name alone still works
    gone = subprocess.run(router, env={**env, "LMEMORY_SH_ONLY": "1"}, capture_output=True, text=True, timeout=60)
    assert gone.returncode == 2 and "LMEMORY_VAULT" in gone.stderr
    code = ("import sys; sys.path.insert(0, sys.argv[1]); import lmemory; "
            "print(lmemory.ask('home', vault=sys.argv[2]).page)")
    out = subprocess.run([sys.executable, "-c", code, str(REPO / "sdk"), str(b)], env={**env, "LMEMORY_VAULT": str(a)},
                         capture_output=True, text=True, timeout=60)
    assert out.stdout.strip() == f"{b}/Agent第二大脑.md", out.stderr  # an explicit vault= beats LMEMORY_VAULT


@POSIX
def test_default_install_lists_and_backs_up_each_settings_file_it_changes(tmp_path):
    env = _env(tmp_path)
    env.pop("LMEMORY_NO_MCP", None)  # wire the apps found in this throwaway HOME (no claude / codex on PATH)
    gemini = tmp_path / "home/.gemini/settings.json"
    gemini.parent.mkdir(parents=True)
    gemini.write_text('{"theme": "dark"}\n', encoding="utf-8")
    res, out = _boot(env, "--lang", "en")
    assert res.returncode == 0 and "gemini-cli" in out["mcp"], res.stdout[-1500:]
    assert json.loads((gemini.parent / "settings.json.lmemory-bak").read_text(encoding="utf-8")) == {"theme": "dark"}
    listed = res.stdout.split("Files changed", 1)[1]
    assert str(gemini) in listed.split("Done.", 1)[0]
    assert "Files and folders created:" in res.stdout and "Lmemory Vault" in res.stdout
    assert out["imported"] == 0 and "Past sessions were not imported" in res.stdout and "--consent" in res.stdout


@POSIX
@pytest.mark.skipif(not shutil.which("npm"), reason="npm packs the release")
def test_release_pack_attaches_what_the_readmes_link_and_what_a_release_install_runs(tmp_path):
    res = subprocess.run(["/bin/sh", str(REPO / "scripts/release_pack.sh"), str(tmp_path / "out")], capture_output=True,
                         text=True, timeout=300)
    assert res.returncode == 0 and "release assets OK" in res.stdout, res.stdout[-1500:] + res.stderr[-1500:]
    names = {p.name for p in (tmp_path / "out").iterdir()}
    assert {"bootstrap.sh", "bootstrap.ps1", "SHA256SUMS"} <= names and any(n.endswith(".tgz") for n in names)


def _desktop_env(tmp: Path, running: str) -> dict:
    env = _env(tmp)
    env.pop("LMEMORY_NO_MCP", None)
    cfg = tmp / "home/Library/Application Support/Claude/claude_desktop_config.json"
    cfg.parent.mkdir(parents=True, exist_ok=True)
    cfg.write_text('{"mcpServers": {"other": {"command": "x"}}}\n', encoding="utf-8")
    env.update({"LMEMORY_CLAUDE_DESKTOP_CONFIG": str(cfg), "LMEMORY_CLAUDE_DESKTOP_RUNNING": running,
                "LMEMORY_VAULT_FILE": str(tmp / "home/.config/lmemory/vault")})
    return env


@POSIX
@pytest.mark.parametrize("minimal", [False, True])
def test_claude_desktop_running_is_left_alone_and_gets_an_extension_instead(tmp_path, minimal):
    env = _desktop_env(tmp_path, "1")
    cfg = Path(env["LMEMORY_CLAUDE_DESKTOP_CONFIG"])
    before = cfg.read_text(encoding="utf-8")
    args = ["--lang", "en", "--no-import"]
    vault_file = Path(env["LMEMORY_VAULT_FILE"])
    if minimal:
        old_default = _english_vault(tmp_path)
        vault_file.parent.mkdir(parents=True)
        vault_file.write_text(str(old_default) + "\n", encoding="utf-8")
        args.extend(["--minimal", "--apps", "claude-desktop", "--vault", str(tmp_path / "lookup's $vault")])
    res, out = _boot(env, *args)
    assert res.returncode == 0, res.stdout[-1500:] + res.stderr[-1500:]
    assert cfg.read_text(encoding="utf-8") == before  # written while running, it would be lost on quit
    assert "claude-desktop" not in out["mcp"] and "Claude Desktop is running" in res.stdout
    retry = re.search(r"then run (.* --connect claude-desktop[^\n]*?); or \(2\)", res.stdout).group(1)
    mcpb = Path(out["claude_desktop_extension"])
    import build_mcpb

    assert mcpb.is_file() and build_mcpb.check(mcpb) == []
    import zipfile

    m = json.loads(zipfile.ZipFile(mcpb).read("manifest.json"))
    assert m["user_config"]["memory_folder"]["default"] == out["vault"]
    env["LMEMORY_CLAUDE_DESKTOP_RUNNING"] = "0"  # quit the app, then the one command the install printed
    res = subprocess.run(["/bin/sh", "-c", retry], env=env, capture_output=True,
                         text=True, timeout=120)
    data = json.loads(cfg.read_text(encoding="utf-8"))
    assert res.returncode == 0, res.stdout
    server = data["mcpServers"]["lmemory"]
    assert server["command"] == str(tmp_path / "home/.local/share/lmemory/bin/lmemory")
    assert server["args"] == ["--vault", out["vault"], "mcp"]
    assert server["env"]["LMEMORY_STATE_DIR"] == str(Path(env["LMEMORY_STATE_DIR"]).resolve())
    if minimal:
        assert vault_file.read_text(encoding="utf-8") == str(old_default) + "\n"
    assert data["mcpServers"]["other"] == {"command": "x"} and (cfg.parent / (cfg.name + ".lmemory-bak")).is_file()
    env["LMEMORY_CLAUDE_DESKTOP_RUNNING"] = "1"  # uninstall while it runs: left alone, and told why
    res = subprocess.run([sys.executable, str(BOOT), "--unregister-mcp"], env=env, capture_output=True, text=True,
                         timeout=120)
    assert res.returncode != 0 and Path(server["command"]).is_file()
    assert "lmemory" in json.loads(cfg.read_text(encoding="utf-8"))["mcpServers"] and "Quit Claude Desktop" in res.stdout


def test_claude_desktop_detection_tells_the_app_from_claude_code(monkeypatch):
    import bootstrap as bs

    monkeypatch.delenv("LMEMORY_CLAUDE_DESKTOP_RUNNING", raising=False)
    monkeypatch.setattr(bs.platform, "system", lambda: "Darwin")
    ps = ("/Users/u/Library/Application Support/Claude/claude-code/2.1/x/claude.app/Contents/MacOS/claude\n"
          "/Users/u/.local/bin/claude\n")
    monkeypatch.setattr(bs.subprocess, "run", lambda *a, **k: subprocess.CompletedProcess(a, 0, ps, ""))
    assert not bs.claude_desktop_running()  # Claude Code alone is not the desktop app
    ps += "/Applications/Claude.app/Contents/MacOS/Claude\n"
    monkeypatch.setattr(bs.subprocess, "run", lambda *a, **k: subprocess.CompletedProcess(a, 0, ps, ""))
    assert bs.claude_desktop_running()


def test_the_release_extension_passes_its_structure_check_and_answers(tmp_path):
    import build_mcpb

    bundle = build_mcpb.build(tmp_path / "Lmemory.mcpb")
    assert build_mcpb.check(bundle) == []
    import zipfile
    with zipfile.ZipFile(bundle) as archive:
        assert archive.read("LICENSE") == (REPO / "LICENSE").read_bytes()


@POSIX
def test_a_second_install_keeps_the_recorded_folder_whatever_the_terminal_language(tmp_path):
    """1.x named the folder from the system's language; 2.0 reads the terminal's. Run again from an English terminal
    after a Chinese install, the installer upgrades the recorded folder instead of making a second one."""
    env = _env(tmp_path)
    res, first = _boot(env, "--lang", "zh")
    assert res.returncode == 0, res.stdout[-1500:] + res.stderr[-1500:]
    zh = Path(first["vault"])
    assert zh.name == "Lmemory 记忆库"
    res, again = _boot(env, "--lang", "en")
    assert res.returncode == 0, res.stdout[-1500:] + res.stderr[-1500:]
    assert Path(again["vault"]) == zh and again["state"] != "new"
    assert not (tmp_path / "home/Documents/Lmemory Vault").exists()


@POSIX
def test_a_crontab_that_cannot_run_does_not_break_the_install(tmp_path):
    """Agents often run the installer in a sandbox where `crontab` is on PATH but cannot be executed: the install
    finishes, and says the nightly job is not there (acceptance report, §1.4)."""
    fake = tmp_path / "bin"
    fake.mkdir()
    cron = fake / "crontab"
    cron.write_text("#!/bin/sh\necho 'crontab: Operation not permitted' >&2\nexit 1\n", encoding="utf-8")  # on PATH …
    cron.chmod(0o755)
    site = tmp_path / "site"
    site.mkdir()
    (site / "sitecustomize.py").write_text(  # … and refused when started, as a sandbox does (PermissionError)
        "import os, subprocess\n_real = subprocess.Popen.__init__\n"
        "def _deny(self, args, *a, **kw):\n"
        "    first = args[0] if isinstance(args, (list, tuple)) else str(args).split()[0]\n"
        "    if os.path.basename(str(first)) == 'crontab':\n"
        "        raise PermissionError(1, 'Operation not permitted', str(first))\n"
        "    return _real(self, args, *a, **kw)\n"
        "subprocess.Popen.__init__ = _deny\n", encoding="utf-8")
    env = _env(tmp_path)
    env["PATH"] = f"{fake}:{env['PATH']}"
    env["PYTHONPATH"] = str(site)
    res, out = _boot(env, "--lang", "en")
    assert res.returncode == 0, res.stdout[-1500:] + res.stderr[-1500:]
    assert "Traceback" not in res.stderr and out.get("timer") is False
    res, out = _boot(env, "--lang", "en", "--timer")  # asked for: never claimed when it is not there
    assert res.returncode == 0 and "Traceback" not in res.stderr, res.stdout[-1500:] + res.stderr[-1500:]
    # "installed" only when a job is really there: launchd's plist (macOS) or a systemd user timer (Linux with a user
    # session, as on GitHub's runners); with neither, the crontab that cannot run means no job
    home = Path(env["HOME"])
    job = ((home / "Library/LaunchAgents/local.dsh-lmemory.daily-evolution.plist").is_file()
           or (home / ".config/systemd/user/dsh-lmemory-daily.timer").is_file())
    assert out.get("timer") is job, res.stdout[-1500:]


@POSIX
def test_uninstall_dry_run_says_would_and_never_removed(tmp_path):
    env = _env(tmp_path)
    res, out = _boot(env, "--lang", "en")
    assert res.returncode == 0, res.stdout[-1500:] + res.stderr[-1500:]
    skill = Path(env["HOME"]) / ".agents/skills/lmemory"
    dry = subprocess.run(["/bin/sh", str(REPO / "scripts/uninstall.sh"), "--dry-run"], env=env, capture_output=True,
                         text=True, timeout=300)
    assert dry.returncode == 0, dry.stderr
    said = [ln for ln in dry.stdout.splitlines() if ln.startswith(("removed", "timer removed", "alias table saved"))]
    assert not said and "would:" in dry.stdout, dry.stdout
    assert skill.is_dir()  # nothing was touched


@POSIX
def test_an_english_dry_run_prints_no_chinese_path(tmp_path):
    env = _env(tmp_path)
    res = subprocess.run([sys.executable, str(BOOT), "--no-open", "--dry-run", "--lang", "en"], env=env,
                         capture_output=True, text=True, timeout=600)
    assert res.returncode == 0, res.stderr
    lines = [ln for ln in res.stdout.splitlines() if not ln.startswith("{")]
    assert not [ln for ln in lines if CJK.search(ln)], [ln for ln in lines if CJK.search(ln)]
    assert any("90 System/Automation/Daily health.md" in ln for ln in lines)
