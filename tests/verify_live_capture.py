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
        assert sum(row.count('- **问**') for row in rows) == receipt['turns']
        subprocess.run(cmd + ['capture','drain'], check=True, env=env)
        assert rows == [p.read_text() for p in pages]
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
