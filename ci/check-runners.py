"""Runner selection policy for the workflows under the current directory.

Used by ci/migration-policy.sh; tested by scripts/test-runner-policy.sh.
"""

import pathlib
import re
import sys

# The shared runner-policy workflow also checks individual job names.
HOSTED_WORKFLOWS = {
    'ci.yml',
    'codeql.yml',
    'compat-nightly.yml',
    'fluent-screenshots.yml',
    'live-iso-e2e.yml',
    'mse-interop.yml',
    'policy.yml',
    'utp-interop.yml',
    'website.yml',
}

failed = False
for path in sorted(pathlib.Path('.github/workflows').glob('*.y*ml')):
    lines = path.read_text(encoding='utf-8').splitlines()

    def indent(line: str) -> int:
        return len(line) - len(line.lstrip(' '))

    def values(index: int) -> list[str]:
        line = lines[index]
        base = indent(line)
        value = line.split(':', 1)[1].split('#', 1)[0].strip()
        if value:
            return [part.strip().strip('"\'') for part in value.strip('[]').split(',') if part.strip()]
        result = []
        for child in lines[index + 1:]:
            stripped = child.strip()
            if not stripped or stripped.startswith('#'):
                continue
            if indent(child) <= base:
                break
            match = re.match(r'^-\s*([^#]+)', stripped)
            if match:
                result.append(match.group(1).strip().strip('"\''))
        return result

    for number, line in enumerate(lines):
        if not re.match(r'^\s*runs-on\s*:', line, re.I):
            continue
        selected = values(number)
        # ARC scale set selected by name alone; GitHub gives it no self-hosted label.
        arc = len(selected) == 1 and selected[0].lower() == 'ci-small'
        hosted = path.name in HOSTED_WORKFLOWS and selected == ['ubuntu-24.04']
        if not hosted and not arc and not any(value.lower() == 'self-hosted' for value in selected):
            print(f'{path}:{number + 1}: runner selection is not allowed', file=sys.stderr)
            failed = True
        if any('${{' in value for value in selected):
            print(f'{path}:{number + 1}: dynamic runner selection requires explicit review', file=sys.stderr)
            failed = True

sys.exit(1 if failed else 0)
