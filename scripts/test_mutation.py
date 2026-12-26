"""Regression cases for the PR mutation selector (no Cargo build needed)."""
import unittest

from mutation import affected, changes, limits


class Selection(unittest.TestCase):
    def setUp(self):
        self.hunks = changes('''+++ b/src/file.rs
@@ -4 +4 @@ fn f()
@@ -13,2 +12,0 @@
+++ b/src/new.rs
@@ -0,0 +1,2 @@
''')

    def matches(self, first, last, path='src/file.rs', extra=(), top_level=False):
        span = {'start': {'line': first}, 'end': {'line': last}}
        operator = {'start': {'line': last}, 'end': {'line': last}}
        fn = None if top_level else {'span': span, 'function_name': 'Type::f'}
        return affected({'file': path, 'span': operator, 'function': fn}, self.hunks, extra)

    def test_whole_function_not_neighbours(self):
        self.assertTrue(self.matches(2, 8))  # operator on unchanged line 8
        self.assertFalse(self.matches(5, 8))
        self.assertFalse(self.matches(2, 8, 'src/other.rs'))

    def test_deletion_only_inside_function(self):
        self.assertTrue(self.matches(10, 14))
        self.assertFalse(self.matches(10, 12))
        self.assertFalse(self.matches(13, 16))

    def test_new_file_and_constant(self):
        self.assertTrue(self.matches(1, 2, 'src/new.rs'))
        self.assertTrue(self.matches(4, 4, top_level=True))
        self.assertFalse(self.matches(5, 5, top_level=True))

    def test_explicit_consumer(self):
        extra = {'src/other.rs::Type::f'}
        self.assertTrue(self.matches(1, 3, 'src/other.rs', extra))
        self.assertFalse(self.matches(1, 3, 'src/file.rs', extra))

    def test_cpu_limits_leave_room_and_stay_positive(self):
        for cpus, tasks, threads in [(1, '1', '1'), (2, '1', '1'), (11, '5', '2'), (32, '16', '8')]:
            self.assertEqual(limits(cpus), (['--jobs', '2', '--jobserver-tasks', tasks], threads))
