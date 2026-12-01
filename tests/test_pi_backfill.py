"""Explicit Pi history pilot: only completed turns from the active branch, with no other host or model."""
import json
import os
import subprocess
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SID = '4b8973fe-b54c-493c-9950-00cbccdd54f0'
SECRET = 'sk-' + 'Abc123XyZ' * 4
pytestmark = pytest.mark.skipif(os.name != 'posix', reason='Pi history pilot runs on POSIX')


def session(path, *, days=0, block=False, sid=SID, extra_rows=None):
    ts = (datetime.now(timezone.utc) - timedelta(days=days)).isoformat()
    header = {'type': 'session', 'version': 3, 'timestamp': ts, 'id': sid, 'cwd': '/work/project'}

    def msg(i, parent, role, text, **extra):
        return {'type': 'message', 'id': i, 'parentId': parent, 'timestamp': ts,
                'message': {'role': role, 'content': [{'type': 'text', 'text': text}], **extra}}

    rows = [header, msg('a', None, 'user', 'How is the orchid migration scheduled? ' + SECRET),
            msg('b', 'a', 'assistant', 'TOOL_PRELUDE', stopReason='toolUse'),
            msg('c', 'b', 'toolResult', 'TOOL_RESULT'),
            msg('d', 'c', 'assistant', 'ABANDONED_BRANCH', stopReason='stop'),
            msg('e', 'c', 'assistant', 'Orchid migration starts next Tuesday.', stopReason='stop'),
            msg('f', 'e', 'user', 'UNFINISHED_TURN' + (' #nocapture' if block else ''))]
    if extra_rows:
        rows.extend(extra_rows(msg))
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text('\n'.join(map(json.dumps, rows)) + '\n', encoding='utf-8')


@pytest.fixture
def trial(tmp_path):
    home = tmp_path / 'home'
    pi = home / '.pi/agent/sessions'
    session(pi / 'work' / 'normal.jsonl')
    session(pi / 'other' / 'excluded.jsonl', block=True, sid='4b8973fe-b54c-493c-9950-00cbccdd54f1')
    session(pi / 'old' / 'old.jsonl', days=7, sid='4b8973fe-b54c-493c-9950-00cbccdd54f2')
    session(pi / 'work' / 'subagent' / 'worker.jsonl', sid='4b8973fe-b54c-493c-9950-00cbccdd54f3')
    session(home / '.codex/sessions/not-pi.jsonl', sid='4b8973fe-b54c-493c-9950-00cbccdd54f4')
    vault = tmp_path / 'vault'
    vault.mkdir()
    env = {'HOME': str(home), 'PATH': os.environ['PATH'], 'PYTHONDONTWRITEBYTECODE': '1',
           'LMEMORY_VAULT': str(vault), 'LMEMORY_STATE_DIR': str(tmp_path / 'state'),
           'LMEMORY_CACHE_DIR': str(tmp_path / 'cache'), 'LMEMORY_NO_QUERY_LOG': '1'}

    def run(*options):
        return subprocess.run([sys.executable, str(ROOT / 'scripts/bootstrap.py'), '--backfill-pi', *options],
                              env=env, capture_output=True, text=True, timeout=20)

    return run, vault, home


def test_only_pi_history_is_imported_once_without_model_or_host_changes(trial):
    run, vault, home = trial
    preview = run('--dry-run')
    assert preview.returncode == 0, preview.stderr
    assert json.loads(preview.stdout)['pages'] == 1
    assert not list(vault.iterdir())
    result = run()
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)['pages'] == 1
    [page] = vault.rglob('*.md')
    assert page.parent.name == 'Pi'
    original = page.read_text(encoding='utf-8')
    assert 'Orchid migration starts next Tuesday.' in original and 'status: imported' in original
    assert 'project_root: /work/project' in original
    assert all(t not in original for t in (SECRET, 'ABANDONED_BRANCH', 'TOOL_PRELUDE', 'TOOL_RESULT', 'UNFINISHED_TURN'))
    assert not (home / '.config').exists() and not (home / '.agents').exists()
    before = page.stat().st_mtime_ns
    result = run()
    assert result.returncode == 0 and json.loads(result.stdout)['pages'] == 0
    assert page.stat().st_mtime_ns == before and page.read_text(encoding='utf-8') == original


def test_pi_pilot_cannot_enable_other_history_or_models(trial):
    run, vault, _ = trial
    for flag in ('--import-distill', '--all', '--timer', '--no-import', '--minimal'):
        assert run(flag).returncode == 2
    assert not list(vault.iterdir())


def test_fork_does_not_reimport_copied_turns_but_includes_new_turns(tmp_path):
    from pi_backfill import read_session

    p = tmp_path / 'fork.jsonl'
    session(p, days=1)
    rows = list(map(json.loads, p.read_text(encoding='utf-8').splitlines()))
    ts = datetime.now(timezone.utc).isoformat()
    rows[0].update(parentSession='/work/original.jsonl', timestamp=ts)
    rows[-2:] = [{**rows[1], 'id': 'g', 'parentId': 'd', 'timestamp': ts},
                 {**rows[-2], 'id': 'h', 'parentId': 'g', 'timestamp': ts}]
    p.write_text('\n'.join(map(json.dumps, rows)) + '\n', encoding='utf-8')
    result = read_session(p)
    assert result is not None and [t['ts'] for t in result['turns']] == [ts]


def test_queued_user_messages_both_survive_a_single_answer(tmp_path):
    from pi_backfill import run

    root = tmp_path / 'pi'
    p = root / 'project' / 'queued.jsonl'
    session(p)
    header, first, second = map(json.loads, p.read_text(encoding='utf-8').splitlines()[:3])
    first['message']['content'][0]['text'] = 'Long first question. ' + 'context ' * 130
    second['message'] = {'role': 'user', 'content': [{'type': 'text', 'text': 'Include the timezone.'}]}
    answer = {**second, 'id': 'reply', 'parentId': second['id'],
              'message': {'role': 'assistant', 'content': 'UTC.', 'stopReason': 'stop'}}
    p.write_text('\n'.join(map(json.dumps, [header, first, second, answer])) + '\n', encoding='utf-8')
    vault = tmp_path / 'vault'
    vault.mkdir()
    assert run(vault, root, False)['pages'] == 1
    [page] = vault.rglob('*.md')
    text = page.read_text(encoding='utf-8')
    assert all(s in text for s in ('Long first question.', 'Include the timezone.', 'UTC.', 'turns: 1'))


def test_incremental_update_preserves_digest_and_manual_sections(trial):
    run, vault, home = trial
    assert run().returncode == 0
    [page] = vault.rglob('*.md')
    # Add a model digest block and manual supplement sections to the existing same-day excerpt
    text = page.read_text(encoding='utf-8')
    text = text.replace('turns: 1\n', 'turns: 1\ndigest_turns: 1\n', 1)
    text = text.replace(
        '\n## 摘录',
        '\n## 定了什么、改了什么（模型提炼）\n\n- Orchid 迁移定在下周二启动（10:00）\n\n## 摘录',
        1,
    )
    text += '\n## 人工补充\n\n- 业务方确认了窗口期。\n\n## 补录原对话\n\n- 手动补录的上下文。\n'
    page.write_text(text, encoding='utf-8')

    # Append a second completed turn to the same session
    session(
        home / '.pi/agent/sessions/work/normal.jsonl',
        extra_rows=lambda msg: [
            msg('g', 'f', 'assistant', 'Rollback takes 10 minutes.', stopReason='stop'),
        ],
    )
    preview = run('--dry-run')
    assert preview.returncode == 0
    assert json.loads(preview.stdout)['updated'] == 1

    updated = run()
    assert updated.returncode == 0, updated.stderr
    report = json.loads(updated.stdout)
    assert report['pages'] == 1 and report['updated'] == 1 and report['turns'] == 2
    after = page.read_text(encoding='utf-8')
    assert 'turns: 2' in after and 'digest_turns: 1' in after and 'project_root: /work/project' in after
    assert 'Orchid 迁移定在下周二启动' in after
    assert 'Rollback takes 10 minutes.' in after
    assert '## 人工补充' in after and '业务方确认了窗口期。' in after
    assert '## 补录原对话' in after and '手动补录的上下文。' in after

    # Re-running with no new turns is idempotent and preserves mtime
    mtime = page.stat().st_mtime_ns
    noop = run()
    assert noop.returncode == 0 and json.loads(noop.stdout)['pages'] == 0
    assert page.stat().st_mtime_ns == mtime


def test_transient_non_stop_assistant_does_not_drop_recovered_turn_but_skips_unfinished_tail(tmp_path):
    from pi_backfill import read_session

    p = tmp_path / 'retry.jsonl'
    ts = datetime.now(timezone.utc).isoformat()
    header = {'type': 'session', 'version': 3, 'timestamp': ts, 'id': SID, 'cwd': '/work/project'}

    def msg(i, parent, role, text, **extra):
        return {'type': 'message', 'id': i, 'parentId': parent, 'timestamp': ts,
                'message': {'role': role, 'content': [{'type': 'text', 'text': text}], **extra}}

    rows = [
        header,
        msg('u1', None, 'user', 'Which cache backend do we use?'),
        msg('a1_err', 'u1', 'assistant', 'TRANSIENT_ERROR', stopReason='error'),
        msg('a1_ok', 'a1_err', 'assistant', 'We use Redis 7.', stopReason='stop'),
        msg('u2', 'a1_ok', 'user', 'What about failover?'),
        msg('a2_abort', 'u2', 'assistant', 'PARTIAL_ABORTED', stopReason='aborted'),
    ]
    p.write_text('\n'.join(map(json.dumps, rows)) + '\n', encoding='utf-8')
    parsed = read_session(p)
    assert parsed is not None
    assert len(parsed['turns']) == 1
    assert parsed['turns'][0]['ask'] == 'Which cache backend do we use?'
    assert parsed['turns'][0]['answer'] == 'We use Redis 7.'


def test_directory_swapped_for_symlink_before_publish_is_refused(tmp_path, monkeypatch):
    import pi_backfill

    root = tmp_path / 'pi'
    session(root / 'project' / 'transcript.jsonl')
    vault, outside = tmp_path / 'vault', tmp_path / 'outside'
    vault.mkdir()
    outside.mkdir()
    original = pi_backfill.read_session
    dest = vault / pi_backfill.FOLDER

    def swap(path):
        dest.parent.mkdir(parents=True)
        dest.symlink_to(outside, target_is_directory=True)
        return original(path)

    monkeypatch.setattr(pi_backfill, 'read_session', swap)
    with pytest.raises(OSError):
        pi_backfill.run(vault, root, False)
    assert not list(outside.iterdir())


def test_vault_ancestor_swap_does_not_redirect_publication(tmp_path, monkeypatch):
    import pi_backfill

    root = tmp_path / 'pi'
    session(root / 'project' / 'transcript.jsonl')
    parent, original, outside = (tmp_path / name for name in ('parent', 'original', 'outside'))
    (parent / 'vault').mkdir(parents=True)
    (outside / 'vault').mkdir(parents=True)
    read = pi_backfill.read_session

    def swap(path):
        parent.rename(original)
        parent.symlink_to(outside, target_is_directory=True)
        return read(path)

    monkeypatch.setattr(pi_backfill, 'read_session', swap)
    assert pi_backfill.run(parent / 'vault', root, False)['pages'] == 1
    assert not list(outside.rglob('*.md'))
    assert len(list(original.rglob('*.md'))) == 1


def test_cleanup_failure_does_not_report_a_published_page_as_unwritten(tmp_path, monkeypatch):
    import pi_backfill

    root, vault = tmp_path / 'pi', tmp_path / 'vault'
    session(root / 'project' / 'transcript.jsonl')
    vault.mkdir()
    unlink = os.unlink

    def fail_temp_cleanup(name, *args, **kwargs):
        if str(name).startswith('.pi-backfill-'):
            raise PermissionError('test cleanup failure')
        return unlink(name, *args, **kwargs)

    with monkeypatch.context() as patch:
        patch.setattr(os, 'unlink', fail_temp_cleanup)
        report = pi_backfill.run(vault, root, False)
    assert report['pages'] == report['cleanup_errors'] == 1
    assert len(list(vault.rglob('*.md'))) == 1


def test_opt_out_after_backfill_does_not_recreate_a_manually_removed_page(trial):
    run, vault, home = trial
    assert run().returncode == 0
    [page] = vault.rglob('*.md')
    before = page.read_bytes()
    session(home / '.pi/agent/sessions/work/normal.jsonl', block=True)
    rerun = run()
    assert rerun.returncode == 0 and json.loads(rerun.stdout)['pages'] == 0
    assert page.read_bytes() == before
    page.unlink()
    assert run().returncode == 0 and not list(vault.rglob('*.md'))


def test_pilot_refuses_a_preexisting_symlink_in_vault_path(tmp_path):
    import pi_backfill

    root = tmp_path / 'pi'
    session(root / 'project' / 'transcript.jsonl')
    outside = tmp_path / 'outside'
    (outside / 'vault').mkdir(parents=True)
    link = tmp_path / 'linked-parent'
    link.symlink_to(outside, target_is_directory=True)
    with pytest.raises(OSError):
        pi_backfill.run(link / 'vault', root, False)
    assert not list((outside / 'vault').iterdir())


def test_pilot_reports_temp_cleanup_even_when_publish_fails(tmp_path, monkeypatch, capsys):
    import pi_backfill

    root, vault = tmp_path / 'pi', tmp_path / 'vault'
    session(root / 'project' / 'transcript.jsonl')
    vault.mkdir()

    def bad_link(*args, **kwargs):
        raise OSError('publication failed')

    def bad_unlink(*args, **kwargs):
        raise PermissionError('cleanup failed')

    with monkeypatch.context() as patch:
        patch.setattr(os, 'link', bad_link)
        patch.setattr(os, 'unlink', bad_unlink)
        with pytest.raises(OSError, match='publication failed'):
            pi_backfill.run(vault, root, False)
    assert 'could not remove a private' in capsys.readouterr().err
    assert not list(vault.rglob('*.md'))


def test_page_limit_marks_omitted_queued_questions(monkeypatch):
    from datetime import date

    import import_sessions

    monkeypatch.setattr(import_sessions, 'PAGE_MAX', 900)
    ts = datetime.now(timezone.utc).isoformat()
    first = 'word ' * 140
    turn = {'ts': ts, 'ask': first, 'questions': [first, 'Follow-up at the page boundary.'], 'answer': 'Answer.'}
    entry = {'day': date.today(), 'turns': [turn], 'agent': 'pi', 'id': SID, 'project': '-', 'title': 'History'}
    page = import_sessions.render(entry, lang='en', local_only=True)
    assert '1 queued questions not shown: page limit' in page
    assert 'Follow-up at the page boundary.' not in page and 'Answer.' in page


def test_noise_user_message_mid_turn_does_not_drop_unanswered_ask():
    import pi_backfill

    branch = [
        {'type': 'message', 'timestamp': '2026-11-29T10:00:00Z', 'message': {'role': 'user', 'content': 'Keep this real ask'}},
        {'type': 'message', 'timestamp': '2026-11-29T10:00:05Z', 'message': {'role': 'user', 'content': '<skill name="demo">noise</skill>'}},
        {'type': 'message', 'timestamp': '2026-11-29T10:00:10Z', 'message': {'role': 'assistant', 'stopReason': 'stop', 'content': [{'type': 'text', 'text': 'Real reply'}]}},
    ]
    turns = pi_backfill.completed_turns(branch, None)
    assert len(turns) == 1 and turns[0]['ask'] == 'Keep this real ask' and turns[0]['answer'] == 'Real reply'
