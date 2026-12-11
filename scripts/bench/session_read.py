"""Compare warm session replay on an identical fixture; see session_read.md."""
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time

PIN = '2e0157dd930767521e3f9ed1a7f61a7b59a0576d'
N = 200


def fixture():
    rows = []
    for turn in range(16):
        call = {'id': f'call_{turn}', 'type': 'function', 'function': {
            'name': 'lookup', 'arguments': json.dumps({'item': turn})}}
        rows.extend([
            {'role': 'user', 'content': f'Look up item {turn}.'},
            {'role': 'assistant', 'content': 'Checking.', 'tool_calls': [call]},
            {'role': 'tool', 'content': f'{turn}: ' + 'sample data ' * 80,
             'name': 'lookup', 'tool_call_id': call['id']},
            {'role': 'assistant', 'content': f'Item {turn}: ' + 'summary ' * 24 + 'done.'},
        ])
    return rows


def run(root, binary, tmp):
    def git(*args):
        return subprocess.check_output(['git', '-C', root, *args], text=True).strip()
    if git('rev-parse', 'HEAD') != PIN or git('status', '--porcelain', '-uno'):
        raise SystemExit('Use an unmodified Hermes v1.0.0 checkout')
    os.environ['HERMES_HOME'] = str(tmp / 'hermes')
    Path(os.environ['HERMES_HOME']).mkdir()
    sys.path.insert(0, str(root))
    from hermes_state import SessionDB
    rows = fixture()
    path = tmp / 'fixture.json'
    path.write_text(json.dumps(rows))
    db = SessionDB()
    try:
        for sid in ['other', 'target']:
            db.create_session(sid, 'cli')
            for msg in rows:
                fields = msg.copy()
                if 'name' in fields:
                    fields['tool_name'] = fields.pop('name')
                db.append_message(sid, **fields)
        read = db.get_messages_as_conversation
        assert not read('missing')
        # Compare all shared replay fields. Hermes also attaches DB identity/time.
        actual = [{('name' if k == 'tool_name' else k): v for k, v in m.items()
                   if k not in {'_db_persisted', 'message_uid', '_tool_call_uids',
                                '_tool_call_uid', 'timestamp'}} for m in read('target')]
        assert len(actual) == len(rows), (len(actual), len(rows))
        for index, (got, expected) in enumerate(zip(actual, rows)):
            assert got == expected, (index, got, expected)
        times = []
        for _ in range(8):
            start = time.perf_counter_ns()
            for _ in range(N):
                read('target')
            times.append((time.perf_counter_ns() - start) / N / 1000)
    finally:
        db.close()
    rust = json.loads(subprocess.check_output([binary, tmp / 'rust.db', path, str(N)]))
    for name, samples in [('Hermes', times[1:]), ('Rust', rust)]:
        print(f'{name} us/read: {[round(s, 2) for s in samples]}; '
              f'median {statistics.median(samples):.2f}')
    print(f'Ratio of medians: {statistics.median(times[1:])/statistics.median(rust):.2f}x')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        run(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), Path(tmp))
