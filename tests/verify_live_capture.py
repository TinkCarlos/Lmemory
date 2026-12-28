"""Opt-in real session regression. Use an already authorized transcript and a disposable vault."""
import argparse
from datetime import datetime
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time


def check_evidence(rows, sources=None):
    """Independently recover each speaker's text from the saved Markdown."""
    spans = {}
    for row in rows:
        _, header, body = row.split('---\n', 2)
        meta = dict(line.split(': ', 1) for line in header.split('\n') if ': ' in line)
        evidence = json.loads(meta['turn_evidence'])
        start = int(meta['turn_start'])
        spans.setdefault((meta['agent'], meta['session'], meta['date']), []).append((start, len(evidence)))
        lines = body.split('\n')
        turns = [i for i, line in enumerate(lines) if line.startswith(('- **问**（', '- **Q** ('))]
        assert len(evidence) == len(turns) == int(meta['turns'])
        for i, record in zip(turns, evidence):
            question, sep, answer = ('）：', '：', '  **答**') if lines[i].startswith('- **问**') else ('): ', ': ', '  **A**')
            first = lines[i].split(question, 1)[1]
            end = i + record['user_lines']
            assert i < end <= len(lines)
            assert all(line.startswith('  ') for line in lines[i+1:end])
            ask = '\n'.join([first] + [line[2:] for line in lines[i+1:end]])
            assert hashlib.sha256(ask.encode()).hexdigest() == record['user_sha256']
            if sources is not None and meta['agent'] == 'antigravity':
                original = sources.get((meta['session'], record['timestamp']))
                if original is not None:
                    assert ask == original, "bridge envelope changed the original request"
            if record['timestamp'] is not None:
                dt = datetime.fromisoformat(record['timestamp'].replace('Z', '+00:00')).astimezone()
                assert dt.date().isoformat() == meta['date'] and dt.strftime('%H:%M') in lines[i].split(question, 1)[0]
            if record['assistant_sha256'] is None:
                assert end == len(lines) or not lines[end].startswith(answer)
                continue
            assert lines[end].startswith(answer + sep)
            reply = [lines[end].removeprefix(answer + sep)]
            end += 1
            while end < len(lines) and lines[end].startswith('  '):
                reply.append(lines[end][2:])
                end += 1
            assert hashlib.sha256('\n'.join(reply).encode()).hexdigest() == record['assistant_sha256']
    for parts in spans.values():
        expected = 1
        for start, count in sorted(parts):
            assert start == expected
            expected += count


def bridge_requests(transcript, sid):
    """Use intact real envelopes as an independent source for plain-text requests."""
    requests = {}
    with Path(transcript).open(encoding='utf-8') as src:
        for line in src:
            if not line.strip():
                continue
            row = json.loads(line)
            if row.get('type') != 'USER_INPUT' or row.get('source') not in (None, 'USER_EXPLICIT'):
                continue
            user, end, _ = (row.get('content') or '').partition('</USER_REQUEST>')
            if not end or not user.startswith('<USER_REQUEST>'):
                continue
            user = user.removeprefix('<USER_REQUEST>').strip().replace('\r\n', '\n')
            _, prompt, tail = user.partition('[END SYSTEM PROMPT]')
            if prompt:
                user = tail.strip().removeprefix('---\n').strip()
            if user.startswith('<skill-bridge>') and '</skill-bridge>' in user:
                user = user.partition('</skill-bridge>')[2].strip()
            elif not prompt:
                continue
            ts = row.get('created_at') or row.get('timestamp')
            if user and ts:
                requests[sid, ts] = user
    return requests


def check(engine, agent, sid, cwd, transcript):
    repo = Path(__file__).resolve().parents[1]
    if agent != 'opencode' and not transcript:
        raise ValueError('specify the original transcript')
    with tempfile.TemporaryDirectory(prefix="live-regression-") as folder:
        root = Path(folder)
        vault = root / 'vault'
        shutil.copytree(repo / 'template-zh', vault)
        state = root / 'state'
        state.mkdir()
        scope = hashlib.sha256(str(vault.resolve()).encode()).hexdigest()[:16]
        (state / 'import.json').write_text(json.dumps(dict(
            consent=True, agents=[agent], history_scope=scope, distill=False)))
        env = dict(os.environ, LMEMORY_STATE_DIR=str(state), LMEMORY_CACHE_DIR=str(root/'cache'),
                   LMEMORY_EMBED='0', LMEMORY_KEYS='0', LMEMORY_HOST_CLI='0',
                   LMEMORY_AUTO_SKILL_SYNC='0', LMEMORY_SESSION_REFLECT='local',
                   LMEMORY_SHARED='0', LMEMORY_VAULT=str(vault))
        cmd = [engine, '--vault', str(vault)]
        if agent == 'antigravity':
            hook = ['agy-hook', 'stop']
            data = dict(cwd=cwd, conversationId=sid, transcriptPath=transcript)
        else:
            hook = ['capture', 'turn', '--agent', agent]
            data = dict(cwd=cwd, session_id=sid, transcript_path=transcript)
        key = hashlib.sha256(f'{agent}/{sid}'.encode()).hexdigest()
        start = time.monotonic()
        workers = [subprocess.Popen(cmd + hook, stdin=subprocess.PIPE, env=env, text=True)
                   for _ in range(3)]
        for worker in workers:
            worker.communicate(json.dumps(data), timeout=30)
            assert worker.returncode == 0
        while time.monotonic() - start < 60:
            files = list(state.rglob(key+'.receipt'))
            if files and not files[0].with_suffix('.json').exists():
                break
            time.sleep(.1)
        else:
            raise RuntimeError('no completed capture, check if session is eligible')
        receipt = json.loads(files[0].read_text())
        assert receipt['agent'] == agent and receipt['turns'] > 0
        assert receipt['status'] == 'indexed'
        captured = datetime.fromisoformat(receipt['indexed_at']).timestamp()
        submitted = int(receipt['generation'].split('-')[0]) / 1e9
        assert 0 <= captured - submitted <= 3, ('late capture', captured-submitted)
        if 'reflection_queued_at' in receipt:
            queued = datetime.fromisoformat(receipt['reflection_queued_at']).timestamp()
            assert captured <= queued <= submitted+60
            while files[0].with_suffix('.reflect').exists():
                if time.monotonic()-start >= 60:
                    raise RuntimeError('local review did not finish')
                subprocess.run(cmd + ['capture','drain'], check=True, env=env)
                time.sleep(.1)
            outcome = json.loads(files[0].with_suffix('.reflected').read_text())
            assert outcome['status']=='local' and outcome['turns']==receipt['turns']
        pages = list((vault/'05 时间日志/会话摘录').glob('*.md'))
        rows = [p.read_text() for p in pages]
        assert rows and all('session: '+sid+'\n' in row for row in rows)
        assert sum(line.startswith('- **问**（') for row in rows for line in row.splitlines()) == receipt['turns']
        originals = bridge_requests(transcript, sid) if agent == 'antigravity' else None
        check_evidence(rows, originals)
        subprocess.run(cmd + ['capture','drain'], check=True, env=env)
        assert rows == [p.read_text() for p in pages]
        # A scheduled run must emit one report, even when a child command
        # also has its own standalone JSON output.
        offline = dict(env, LMEMORY_NO_CAPTURE='1', LMEMORY_NO_QUERY_LOG='1',
                       LMEMORY_KEYS_ENV=str(root/'no-keys'), LMEMORY_NOTIFY='0')
        output = subprocess.check_output(cmd + ['nightly', '--steps', 'checkup,cocite'],
                                         env=offline, text=True, timeout=90)
        report = json.loads(output)
        assert report['nightly'] == 'ok' and report['timing']['verified']
        assert [row['step'] for row in report['steps']] == ['checkup', 'cocite']
        for step in report['steps']:
            assert step['state'] == 'ok' and step['model_calls'] == step['chars_sent'] == 0
            assert step[step['step']]
        for page in ['日更健康.md', '夜间维护.md']:
            assert report['timing']['run_id'] in (vault / '90 系统文件/自动化' / page).read_text()
        assert rows == [p.read_text() for p in pages]
        if agent == 'codex':
            sessions = root / 'sessions'
            sessions.mkdir()
            env['LMEMORY_CODEX_SESSIONS'] = str(sessions)
            staged = sessions / Path(transcript).name
            data['transcript_path'] = str(staged)
            subprocess.run(cmd + hook, input=json.dumps(data), text=True, env=env, check=True)
            job = files[0].with_suffix('.json')
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                if job.exists() and json.loads(job.read_text()).get('waiting') == 'source':
                    break
                time.sleep(.05)
            waiting = json.loads(job.read_text())
            assert waiting['waiting'] == 'source'
            subprocess.run(cmd + ['capture', 'drain'], check=True, env=env)
            assert json.loads(job.read_text()) == waiting
            shutil.copy2(transcript, staged)
            subprocess.run(cmd + ['capture', 'drain'], check=True, env=env)
            assert not job.exists() and json.loads(files[0].read_text())['generation'] == waiting['generation']
            assert rows == [p.read_text() for p in pages]
            print('missing source retained, restored and verified')
        print(agent, len(rows), 'pages', receipt['turns'], 'turns',
              round(time.monotonic()-start,3), 's')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('engine', type=Path)
    parser.add_argument('agent', choices=['codex','opencode','antigravity'])
    parser.add_argument('sid')
    parser.add_argument('cwd')
    parser.add_argument('transcript', nargs='?', default='')
    check(**vars(parser.parse_args()))
