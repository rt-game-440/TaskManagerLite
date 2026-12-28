"""汇总 lcov 行覆盖率，口径：只算 crates/{core,app}/src，排除测试代码。
用法：python scripts/coverage.py <lcov 文件>
"""
import collections, pathlib, re, sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
TEST_ATTR = re.compile(r'^(\s*)#\[cfg\(test\)\]')


def test_code(path):
    """返回 (测试专用行号集合, 测试专用子模块名)。依赖 rustfmt 的缩进。"""
    lines = path.read_text(encoding='utf-8').splitlines()
    skipped, modules = set(), []
    i = 0
    while i < len(lines):
        m = TEST_ATTR.match(lines[i])
        if not m:
            i += 1
            continue
        indent, j = m.group(1), i + 1
        while j < len(lines) and lines[j].lstrip().startswith('#['):
            j += 1
        head = lines[j].rstrip()
        mod = re.match(r'\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+);', head)
        if mod:
            modules.append(mod.group(1))
        # 单行条目到此结束；否则找同缩进的收尾括号
        if not head.endswith((';', ',', '}')):
            while j + 1 < len(lines) and not re.match(indent + r'[}\])][;,]?\s*$', lines[j]):
                j += 1
        skipped.update(range(i + 1, j + 2))
        i = j + 1
    return skipped, modules


def scan():
    sources = sorted(p for c in ('core', 'app') for p in (ROOT / 'crates' / c / 'src').rglob('*.rs'))
    skipped, test_paths = {}, []
    for p in sources:
        skipped[p], modules = test_code(p)
        base = p.parent if p.stem in ('lib', 'main', 'mod') else p.with_suffix('')
        for name in modules:
            test_paths += [base / f'{name}.rs', base / name]
    return {p: s for p, s in skipped.items()
            if not any(p == t or t in p.parents for t in test_paths)}


def main(lcov):
    files = scan()
    hits = collections.defaultdict(dict)
    current = None
    for line in pathlib.Path(lcov).read_text(encoding='utf-8').splitlines():
        if line.startswith('SF:'):
            current = pathlib.Path(line[3:]).resolve()
        elif line.startswith('DA:') and current in files:
            number, count = map(int, line[3:].split(',')[:2])
            if number not in files[current]:
                hits[current][number] = max(count, hits[current].get(number, 0))
    if not hits:
        sys.exit('lcov 中没有匹配到任何源文件')

    rows = [(p.relative_to(ROOT / 'crates').as_posix(), sum(c > 0 for c in h.values()), len(h))
            for p, h in hits.items()]

    def show(label, part):
        done, total = sum(r[1] for r in part), sum(r[2] for r in part)
        print(f'{label:<48} {done:>6} / {total:<6} {100 * done / total:6.2f}%')

    for crate in ('core', 'app'):
        show(f'tml-{crate}', [r for r in rows if r[0].startswith(crate + '/')])
    show(f'合计（{len(rows)} 个文件）', rows)
    print('\n未覆盖行数最多的文件：')
    for row in sorted(rows, key=lambda r: r[1] - r[2])[:15]:
        show('  ' + row[0], [row])


if __name__ == '__main__':
    main(sys.argv[1])
