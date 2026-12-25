"""python -B -m unittest test_ci    (from this folder): the two checks on texts written for them."""
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import check_github as g
import format_check as f

FORM = '''name: Bug
description: "Wrong: here"
labels: ["bug", 'a b', plain]
body:
  - type: textarea
    id: what
    attributes:
      label: What
      description: >
        one
        two
      value: |
        a: b
          - c
    validations:
      required: true
'''
FLOW = '''name: CI
on:
  push:
    branches: [main]
permissions:
  contents: read
jobs:
  a:
    runs-on: windows-2022
    timeout-minutes: 5
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
      - name: x
        run: |
          echo a: b   # stays
'''


class Yaml(unittest.TestCase):
    def test_what_it_reads(self):
        d = g.Reader(FORM).read()
        self.assertEqual((d['description'], d['labels']), ('Wrong: here', ['bug', 'a b', 'plain']))
        self.assertEqual(d['body'][0]['attributes'], {'label': 'What', 'description': 'one two\n', 'value': 'a: b\n  - c\n'})
        self.assertIs(d['body'][0]['validations']['required'], True)

    def test_what_it_refuses(self):
        for bad in ('a: b: c', 'a: x\n  b: y', 'a: 1\na: 2', 'a: "b', 'a: [b', 'a: `b`', 'a:\n\tb: 1', 'a: {b: 1}', 'a: &x b', 'just text', 'a: b:'):
            with self.assertRaises(g.Bad, msg=bad):
                g.Reader(bad).read()

    def test_forms(self):
        path = '.github/ISSUE_TEMPLATE/x.yml'
        self.assertEqual(g.check(path, FORM), [])
        for old, new in (('id: what\n', 'id: a b\n'), ('type: textarea', 'type: text'), ('label: What', 'lable: What'),
                         ('required: true', 'required: yes'), ('labels:', 'label:')):
            self.assertTrue(g.check(path, FORM.replace(old, new)), new)

    def test_workflows(self):
        path = '.github/workflows/x.yml'
        self.assertEqual(g.check(path, FLOW), [])
        for old, new in (('3d3c42e5aac5ba805825da76410c181273ba90b1', 'v7'), ('contents: read', 'contents: write'), ('    timeout-minutes: 5\n', ''),
                         ('echo a: b', 'echo ${{ secrets.X }}'), ('    runs-on: windows-2022\n', '    needs: b\n    runs-on: windows-2022\n')):
            self.assertTrue(g.check(path, FLOW.replace(old, new)), new)


class Format(unittest.TestCase):
    def test_the_list_may_only_get_shorter(self):
        self.assertEqual(f.verdict({'a', 'b'}, {'a', 'b'}, {'a', 'b'}), ([], []))
        self.assertEqual(f.verdict({'a', 'new'}, {'a', 'done', 'gone'}, {'a', 'done'}), (['new'], ['done', 'gone']))


if __name__ == '__main__':
    unittest.main()
