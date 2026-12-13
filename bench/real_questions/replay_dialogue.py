"""Paired dialogue replay for a private, frozen v6 snapshot (never a live vault).

One JSONL input per conversation: {project, questions: [...], translation: ...}.
Supply the original project from the input log, not the retrieved page. The separate
labels file follows replay_evidence, with no query overrides. Score only the final
turn, but record all prefix costs. Run each arm in a fresh process.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tempfile
import time

import tiktoken

from replay_evidence import ask, check_quotes, local_reader, measure, readback, request, resolve, sha

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'sdk'))
from lmemory.delta import CitationView, DeltaSession
from lmemory.facts import fact_context


def replay(proc, vault, stream, mode, translated, client, count, reader, expand):
    questions = stream['questions']
    if (set(stream) - {'project', 'questions', 'translation'} or not isinstance(questions, list)
            or len(questions) < 2 or not stream['project'].strip()):
        raise ValueError('expected ordered user turns and a project')
    project = None if mode == 'single' else stream['project']
    client.reset_dialogue()
    thread = 'window' if mode == 'auto' else None
    inputs = [] if mode == 'single' else questions[:-1]
    inputs = inputs + [stream['translation'] if translated else questions[-1]]
    costs = []
    for i, query in enumerate(inputs):
        calls = []

        def send(params):
            args = params['arguments']
            if (set(args) - {'query', 'project', 'route'} or args.get('project') != project
                    or args['query'] != query or args['route'] not in ('evidence', 'search')):
                raise RuntimeError('unexpected input')
            result, _, msg, line = request(proc, 'tools/call', params)
            calls.append((params, msg, line))
            return result['content'][0]['text']

        start = time.perf_counter()
        receipt = client.ask(send, query, conversation_id=thread, project=project)
        view = CitationView(receipt)
        read = readback(vault, receipt)
        proof = json.loads(read) if read else None
        if proof and view.restore_verification(view.verification(**proof)) != proof:
            raise RuntimeError('verification lost data')
        context = fact_context(view, proof, concise=True)
        elapsed = (time.perf_counter() - start) * 1000
        if view.restore() != receipt:
            raise RuntimeError('citation mismatch')
        check_quotes(view, context)
        meta = calls[0][0]['_meta']
        history = [meta['lmemory/after'], *meta.get('lmemory/earlier', [])] if 'lmemory/after' in meta else []
        if (set(meta) - {'lmemory/delta', 'lmemory/after', 'lmemory/earlier', 'lmemory/day'}
                or (history and (not thread or history != [sha(q.strip()) for q in inputs[:i][::-1]][:len(history)]))):
            raise RuntimeError('invalid user history')
        row = dict(ms=round(elapsed, 3), depth=len(history), day='lmemory/day' in meta,
                   prior='prior replies:' in receipt, receipt_sha=sha(receipt), verification_sha=sha(read),
                   model_sha=sha(context), restored=count(receipt), fact_context=count(query) + count(context),
                   wire=count(query) + count(read) + sum(count(m)+count(r) for _, m, r in calls),
                   local_bytes=client.stats['local_bytes'], fallbacks=client.stats['fallbacks'])
        if reader:
            row['prefill'] = reader(query, context)
        costs.append(row)
    if expand:
        start = time.perf_counter()
        n = len(calls)
        full = client.ask(send, inputs[-1], route='search', conversation_id=thread, project=project)
        extended = fact_context(CitationView(full), previous=view, concise=True)
        before = re.findall(r'(?m)^- (.+?\.md) tier=', receipt)
        after = re.findall(r'(?m)^- (.+?\.md) tier=', full)
        if before != after and ('\nlinked questions: ' not in receipt or before[:1] != after[:1]):
            raise RuntimeError('expanded citations changed')
        row['expand_ms'] = round((time.perf_counter() - start) * 1000, 3)
        row['expand_wire'] = sum(count(m)+count(r) for _, m, r in calls[n:])
        row['expand_context'] = count(extended)
        check_quotes(CitationView(full), context + '\n' + extended)
        for page, line in re.findall(r'(?m)^- (.+?\.md) tier=.* L(\d+) \(context\)$', receipt):
            if f'\n  L{line}:' not in full.partition(f'- {page} tier=')[2].split('\n- ', 1)[0]:
                raise RuntimeError('lost deferred line')
    return costs, receipt, context, full if expand else None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('vault', 'index', 'models', 'binary', 'streams', 'labels'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--mode', choices=('single', 'control', 'auto'), required=True)
    parser.add_argument('--translated', action='store_true')
    parser.add_argument('--expand', action='store_true')
    parser.add_argument('--local-mlx', type=Path)
    args = parser.parse_args()
    vault = args.vault.resolve(strict=True)
    reader = local_reader(args.local_mlx) if args.local_mlx else None
    encode = tiktoken.get_encoding('o200k_base').encode_ordinary
    streams = [json.loads(s) for s in args.streams.read_text().splitlines()]
    labels = [dict(json.loads(s), group='stream_en' if args.translated else 'stream_zh')
              for s in args.labels.read_text().splitlines()]

    def count(text):
        return len(encode(text))

    results = []
    with tempfile.TemporaryDirectory() as tmp:
        source = sqlite3.connect(args.index.resolve().as_uri() + '?mode=ro', uri=True)
        schema = source.execute("SELECT v FROM meta WHERE k='schema'").fetchone()[0]
        key = hashlib.sha1(f'{schema}:{vault}'.encode()).hexdigest()[:12]
        dest = sqlite3.connect(Path(tmp) / f'recall-{key}.sqlite')
        try:
            source.backup(dest)
            gold = list(resolve(labels, source))
        finally:
            dest.close()
            source.close()
        env = dict(PATH=os.environ['PATH'], HOME=str(Path.home()), TMPDIR=tmp, HF_HUB_OFFLINE='1',
                   LMEMORY_CACHE_DIR=tmp, LMEMORY_STATE_DIR=tmp, LMEMORY_NO_QUERY_LOG='1', LMEMORY_NO_CAPTURE='1',
                   LMEMORY_AUTO_SKILL_SYNC='0', LMEMORY_COMPACT='1', LMEMORY_MODEL_DIR=str(args.models.resolve(strict=True)),
                   LMEMORY_EMBED='1', LMEMORY_EMBED_MODEL='multilingual-e5-small-int8', LMEMORY_QUESTION_MODEL='labse-int8',
                   LMEMORY_RERANK='budget', LMEMORY_PARALLEL_RERANK='1', LMEMORY_INTENT='1', LMEMORY_DIALOGUE='1',
                   LMEMORY_PROGRESS='1')
        log = Path(tmp) / 'server.log'
        with log.open('w') as err, subprocess.Popen([args.binary.resolve(), '--vault', vault, 'mcp'], env=env,
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=err, text=True) as proc:
            setup = 0
            for method, params in [('initialize', {'protocolVersion': '2025-06-18', 'capabilities': {},
                                    'clientInfo': {'name': 'replay-evidence', 'version': '1'}}), ('tools/list', {})]:
                _, _, msg, response = request(proc, method, params)
                setup += count(msg) + count(response)
            _, warm, _, _ = ask(proc, 'Lmemory 会话历史检索', 'evidence')
            warm_end = log.stat().st_size
            client = DeltaSession(vault)
            for stream, (case, raw, rel) in zip(streams, gold, strict=True):
                if 'query' in case or raw != stream['questions'][-1]:
                    raise ValueError('mismatched input or label override')
                costs, receipt, context, full = replay(proc, vault, stream, args.mode, args.translated, client,
                                                       count, reader, args.expand)
                grade = measure(receipt, case, rel)
                if full:
                    other = measure(full, case, rel)
                    if (other['markers'] > grade['markers'] or (other['turn_rank'] and not grade['turn_rank'])
                            or (other['page_rank'] and not grade['page_rank'])):
                        raise RuntimeError('deferring context lost scored evidence')
                if sum(m in context for m in case['markers']) < grade['markers']:
                    raise RuntimeError('lost marker')
                # Stricter than a page or any matching turn: only the first answer on that page.
                direct = re.split(r'(?m)^(?:associated:|knowledge_base:)', receipt)[0]
                head = re.split(r'(?m)^- (.+?\.md) tier=', direct, maxsplit=2)
                answer = re.search(r'(?m)^  L(\d+): \*\*(?:答|A)\*\*[:：]', head[2]) if len(head) > 2 else None
                strict = bool(answer and head[1] == rel and case['answer_line'] <= int(answer[1]) <= case['answer_end'])
                results.append(dict(grade, strict=strict, prefix=costs[:-1], end_ms=costs[-1]['ms'], **costs[-1]))
        messages = log.read_text()
        if proc.returncode or re.search('unavailable|inference failed|encoding failed|retrying serially', messages):
            raise RuntimeError('incomplete local inference')
        probes = log.read_bytes()[warm_end:].count(b'[progress] question-search:')
        if args.translated and not probes:
            raise RuntimeError('no live translated question search')
        print(json.dumps(dict(results=results, mode=args.mode, translated=args.translated, warmup_ms=warm,
                              setup_tokens=setup, probes=probes,
                              **{k: hashlib.sha256(getattr(args, k).read_bytes()).hexdigest()
                                 for k in ('binary', 'streams', 'labels')})))


if __name__ == '__main__':
    main()
