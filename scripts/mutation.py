"""Run cargo-mutants for whole changed functions and reviewed indirect paths."""
import argparse
import json
import os
import re
import subprocess
import tempfile
from collections import defaultdict
from pathlib import Path


def changes(diff):
    """Zero-context hunks in new-file coordinates. A deletion is a gap."""
    hunks = defaultdict(list)
    for line in diff.splitlines():
        if line.startswith('+++ '):
            path = line[4:].removeprefix('b/').rstrip('\t')
        elif line.startswith('@@ '):
            match = re.search(r'\+(\d+)(?:,(\d+))? @@', line)
            if not match:
                raise ValueError(f'Unexpected hunk: {line}')
            start, size = match.groups()
            hunks[path].append((int(start), int(size or 1)))
    return hunks


def scope(mutant):
    fn = mutant['function']
    return mutant['file'] + ('::' + fn['function_name'] if fn else '')


def affected(mutant, hunks, extra):
    if scope(mutant) in extra or mutant['file'] in extra:
        return True
    span = (mutant['function'] or mutant)['span']
    first, last = span['start']['line'], span['end']['line']
    for start, size in hunks.get(mutant['file'], []):
        if size == 0:
            if first <= start < last:
                return True
        elif first < start + size and start <= last:
            return True
    return False


def output(*args):
    return subprocess.check_output(args, text=True)


def limits(cpus):
    """Two mutants at a time on about half the CPUs. More only adds contention."""
    half = max(1, cpus // 2)
    return ['--jobs', '2', '--jobserver-tasks', str(half)], str(max(1, half // 2))


def selection_diff(selected):
    """Mark selected source lines for --in-diff (no source files are modified)."""
    lines = defaultdict(set)
    for mutant in selected:
        lines[mutant['file']].add(mutant['span']['start']['line'])
    for path, positions in lines.items():
        source = Path(path).read_text(encoding='utf-8').splitlines()
        yield f'--- a/{path}\n+++ b/{path}\n'
        for n in sorted(positions):
            yield f'@@ -{n},1 +{n},1 @@\n-\n+{source[n - 1]}\n'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--base', default='origin/main')
    parser.add_argument('--list', action='store_true', help='preview selection only')
    parser.add_argument('extra', nargs='*', help='additional path.rs or path.rs::Type::fn')
    args = parser.parse_args()
    if output('git', 'ls-files', '--others', '--exclude-standard', '--', '*.rs'):
        parser.error('Stage new Rust files before selecting mutations')
    base = output('git', 'merge-base', args.base, 'HEAD').strip()
    diff = output('git', '-c', 'core.quotePath=false', 'diff', '--no-ext-diff',
                  '--no-color', '--no-renames', '--dst-prefix=b/', '-U0', base, '--', '*.rs')
    hunks = changes(diff)
    cargo = ['cargo', 'mutants', '--workspace']
    inventory = json.loads(output(*cargo, '--list', '--json'))
    unknown = set(args.extra) - {scope(m) for m in inventory} - {m['file'] for m in inventory}
    if unknown:
        parser.error(f'No mutation targets match: {sorted(unknown)}')
    selected = [m for m in inventory if affected(m, hunks, args.extra)]
    print(f'Base {base}: {len(selected)} of {len(inventory)} mutations in scope', flush=True)
    if not selected:
        parser.error('No mutation targets. Review indirect paths or document N/A for non-code changes.')
    with tempfile.TemporaryDirectory() as directory:
        patch = Path(directory) / 'scope.diff'
        patch.write_text(''.join(selection_diff(selected)), encoding='utf-8')
        cargo += ['--in-diff', str(patch)]
        actual = [m['name'] for m in json.loads(output(*cargo, '--list', '--json'))]
        if sorted(actual) != sorted(m['name'] for m in selected):
            parser.error('cargo-mutants filter did not reproduce the selected inventory')
        for name in sorted({scope(m) for m in selected}):
            print(name, flush=True)
        if not args.list:
            jobs, threads = limits(os.cpu_count() or 1)
            raise SystemExit(subprocess.call(
                ['nice', '-n', '10', *cargo, '--test-workspace', 'true', *jobs],
                env={'NEXTEST_TEST_THREADS': threads, **os.environ}))


if __name__ == '__main__':
    main()
