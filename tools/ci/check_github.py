#!/usr/bin/env python3
"""Reads every YAML file under .github and says what GitHub would refuse. Needs nothing but Python.

  python tools/ci/check_github.py [folder]

The reader knows a small, strict part of YAML: maps, lists, block texts, quoted and plain values, flow lists of plain
values. What it does not know it refuses, so a file that passes is YAML for every other reader as well. Then the shape:
issue forms, workflows (every action pinned to a commit, no secrets, no write rights except where listed), Dependabot and
the label rules.
"""
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


class Bad(Exception):
    pass


def scalar(s, at):
    """A value that stands on one line."""
    s = s.strip()
    if s[:1] == '"':
        m = re.fullmatch(r'"((?:[^"\\]|\\["\\nt/])*)"(?:\s+#.*)?', s)
        if not m:
            raise Bad(f'line {at}: a quoted text that does not end, or an escape this reader does not know')
        return re.sub(r'\\(.)', lambda e: {'n': '\n', 't': '\t'}.get(e[1], e[1]), m[1])
    if s[:1] == "'":
        m = re.fullmatch(r"'((?:[^']|'')*)'(?:\s+#.*)?", s)
        if not m:
            raise Bad(f'line {at}: a quoted text that does not end')
        return m[1].replace("''", "'")
    s = re.sub(r'\s+#.*$', '', s)
    if s[:1] == '[':
        if s[-1] != ']':
            raise Bad(f'line {at}: a list in brackets must end on its line')
        inner = s[1:-1].strip()
        parts = re.findall(r'\s*("(?:[^"\\]|\\.)*"|\'[^\']*\'|[^,\[\]{}"\']+)\s*(?:,|$)', inner)
        if ','.join(p.strip() for p in parts) != re.sub(r'\s*,\s*', ',', inner):
            raise Bad(f'line {at}: a list this reader does not know')
        return [scalar(p, at) for p in parts]
    if s[:1] in '!&*?|>%@`{},]#' and s:
        raise Bad(f'line {at}: a plain value may not begin with {s[0]}: put it in quotes')
    if ': ' in s or s.endswith(':') or s.startswith('- '):
        raise Bad(f'line {at}: a plain value with a colon and a space: put it in quotes')
    if s in ('true', 'false'):
        return s == 'true'
    if s in ('', '~', 'null'):
        return None
    return int(s) if re.fullmatch(r'-?(0|[1-9]\d*)', s) else s


KEY = re.compile(r'''("[^"]*"|'[^']*'|[A-Za-z0-9_.$/*-]+)\s*:(?=\s|$)(.*)''')


class Reader:
    def __init__(self, text):
        if '\t' in text:
            raise Bad('a tab')
        self.lines = [(n, len(x) - len(x.lstrip(' ')), x.strip(' ')) for n, x in enumerate(text.split('\n'), 1)]
        self.k = 0

    def next(self):
        while self.k < len(self.lines) and (not self.lines[self.k][2] or self.lines[self.k][2][0] == '#'):
            self.k += 1
        return self.lines[self.k] if self.k < len(self.lines) else (0, -1, '')

    def read(self):
        value = self.node(0)
        n, _, _ = self.next()
        if n:
            raise Bad(f'line {n}: out of place')
        return value

    def node(self, indent):
        n, i, s = self.next()
        if i < indent:
            return None
        return self.sequence(i) if s == '-' or s.startswith('- ') else self.mapping(i)

    def sequence(self, indent):
        out = []
        while True:
            n, i, s = self.next()
            if i != indent or not (s == '-' or s.startswith('- ')):
                if i > indent:
                    raise Bad(f'line {n}: out of place')
                return out
            rest = s[1:].lstrip(' ')
            if not rest or rest[0] == '#':
                self.k += 1
                out.append(self.node(indent + 1))
            elif KEY.match(rest):
                self.lines[self.k] = (n, indent + len(s) - len(rest), rest)
                out.append(self.mapping(indent + len(s) - len(rest)))
            else:
                self.k += 1
                out.append(self.value(rest, n, indent))

    def mapping(self, indent):
        out = {}
        while True:
            n, i, s = self.next()
            if i != indent:
                if i > indent:
                    raise Bad(f'line {n}: out of place')
                return out
            m = KEY.match(s)
            if not m:
                if s.startswith('- '):
                    return out
                raise Bad(f'line {n}: not a key: {s[:40]}')
            key = m[1].strip('"\'')
            if key in out:
                raise Bad(f'line {n}: {key} is there twice')
            self.k += 1
            rest = m[2].strip()
            if rest and rest[0] != '#':
                out[key] = self.value(rest, n, indent)
            else:
                _, below, first = self.next()
                out[key] = self.node(indent if below == indent and first.startswith('- ') else indent + 1)

    def value(self, s, at, indent):
        if s[0] not in '|>':
            return scalar(s, at)
        if not re.fullmatch(r'[|>][-+]?(\s+#.*)?', s):
            raise Bad(f'line {at}: a block text this reader does not know')
        out, inner = [], None
        while self.k < len(self.lines):
            n, i, line = self.lines[self.k]
            if line and i <= indent:
                break
            if line and inner is None:
                inner = i
            if line and i < inner:
                raise Bad(f'line {n}: less indented than its text')
            out.append(' ' * (i - inner) + line if line else '')
            self.k += 1
        return (' ' if s[0] == '>' else '\n').join(out).strip('\n') + '\n'


def form(d, need):
    need(isinstance(d.get('name'), str) and isinstance(d.get('description'), str), 'a form needs a name and a description')
    need(not set(d) - {'name', 'description', 'title', 'labels', 'body', 'assignees', 'projects', 'type'}, 'a key a form does not have')
    need(isinstance(d.get('body'), list) and d['body'], 'a form needs a body')
    ids, labels = [], []
    for b in d.get('body') or []:
        kind, attr = b.get('type'), b.get('attributes') or {}
        need(kind in ('markdown', 'input', 'textarea', 'dropdown', 'checkboxes'), f'type {kind}')
        need(not set(b) - {'type', 'id', 'attributes', 'validations'}, f'a key a part of a form does not have: {sorted(b)}')
        if kind == 'markdown':
            need(isinstance(attr.get('value'), str), 'markdown without a value')
            continue
        need(isinstance(attr.get('label'), str), f'{kind} without a label')
        ids.append(b.get('id')); labels.append(attr.get('label'))
        need(re.fullmatch(r'[A-Za-z0-9_-]+', b.get('id') or '') is not None, f'id {b.get("id")}')
        if kind == 'dropdown':
            o = attr.get('options')
            need(isinstance(o, list) and o and all(isinstance(x, str) for x in o) and len(set(o)) == len(o), 'options are texts, each once')
            need('None' not in (o or []), '"None" is reserved')
        if kind == 'checkboxes':
            need(all(isinstance(o.get('label'), str) for o in attr.get('options') or [{}]), 'a box without a label')
        need(all(isinstance(v, bool) for v in (b.get('validations') or {}).values()), 'required is true or false')
    need(ids, 'a form needs one part that is not markdown')
    need(len(set(ids)) == len(ids) and len(set(labels)) == len(labels), 'ids and labels may be there once')


# Workflows that may write, and what.
WRITES = {'labeler.yml': {'pull-requests'}}


def workflow(d, need, name, text):
    need('on' in d and isinstance(d.get('jobs'), dict) and d['jobs'], 'a workflow needs "on" and jobs')
    need(isinstance(d.get('permissions'), dict), 'a workflow must state its permissions')
    need('secrets.' not in text, 'no workflow here may need a secret')
    for who in [d, *(d.get('jobs') or {}).values()]:
        rights = who.get('permissions') or {}
        for k, v in rights.items():
            need(v in ('read', 'none') or (v == 'write' and k in WRITES.get(name, ())), f'permission {k}: {v}')
    for job, j in (d.get('jobs') or {}).items():
        need(re.fullmatch(r'[A-Za-z_][\w-]*', job) is not None, f'job name {job}')
        need(isinstance(j.get('runs-on'), str), f'{job}: runs-on')
        need(isinstance(j.get('timeout-minutes'), int), f'{job}: a job needs a time limit')
        for w in [j['needs']] if isinstance(j.get('needs'), str) else j.get('needs') or []:
            need(w in d['jobs'], f'{job} needs {w}, which is not there')
        need(isinstance(j.get('steps'), list) and j['steps'], f'{job}: steps')
        for s in j.get('steps') or []:
            need(('uses' in s) != ('run' in s), f'{job}: a step has either uses or run')
            if 'uses' in s and not s['uses'].startswith('./'):
                need(re.fullmatch(r'[\w.-]+/[\w./-]+@[0-9a-f]{40}', s['uses']) is not None, f'{job}: {s["uses"]} is not pinned to a commit')


def check(path, text):
    """What is wrong with one file: a list of texts."""
    out, name, folder = [], os.path.basename(path), os.path.basename(os.path.dirname(path))
    need = lambda ok, why: None if ok else out.append(why)
    try:
        d = Reader(text).read()
        if not isinstance(d, dict):
            raise Bad('not a map')
        if folder == 'ISSUE_TEMPLATE' and name == 'config.yml':
            need(isinstance(d.get('blank_issues_enabled'), bool), 'blank_issues_enabled')
            for c in d.get('contact_links') or []:
                need(set(c) == {'name', 'url', 'about'} and c['url'].startswith('https://'), 'a link needs name, url and about')
        elif folder == 'ISSUE_TEMPLATE':
            form(d, need)
        elif folder == 'workflows':
            workflow(d, need, name, text)
        elif name == 'dependabot.yml':
            need(d.get('version') == 2, 'version 2')
            for u in d.get('updates') or [{}]:
                need({'package-ecosystem', 'directory', 'schedule'} <= set(u), 'an update needs ecosystem, directory and schedule')
        elif name == 'labeler.yml':
            for label, rules in d.items():
                need(isinstance(rules, list) and all('changed-files' in r for r in rules), f'label {label}')
    except (Bad, AttributeError, TypeError, KeyError) as e:
        out.append(str(e) if isinstance(e, Bad) else f'not the shape GitHub expects ({type(e).__name__}: {e})')
    return out


def main():
    top = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, '.github')
    bad = n = 0
    for folder, _, files in sorted(os.walk(top)):
        for f in sorted(files):
            if f.endswith(('.yml', '.yaml')):
                n += 1
                with open(os.path.join(folder, f), encoding='utf-8') as h:
                    wrong = check(os.path.join(folder, f), h.read())
                print(f'{"FAIL" if wrong else "ok  "} {os.path.relpath(os.path.join(folder, f), top)}')
                for w in wrong:
                    print(f'     {w}')
                bad += bool(wrong)
    print(f'{n} files, {bad} with faults')
    sys.exit(1 if bad or not n else 0)


if __name__ == '__main__':
    main()
