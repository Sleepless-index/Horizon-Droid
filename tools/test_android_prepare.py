import tempfile
import unittest
from pathlib import Path

import android_prepare


def library(name, path, sha1, rules=None):
    entry = {'name': name, 'downloads': {'artifact': {'path': path, 'sha1': sha1, 'url': f'https://example.invalid/{path}'}}}
    if rules is not None:
        entry['rules'] = rules
    return entry


FREETYPE = 'org/lwjgl/lwjgl-freetype/3.4.3/lwjgl-freetype-3.4.3.jar'
GLFW = 'org/lwjgl/lwjgl-glfw/3.4.3/lwjgl-glfw-3.4.3.jar'


class LibraryFilesTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name)

    def tearDown(self):
        self.directory.cleanup()

    def paths(self, manifests):
        return sorted(path.relative_to(self.root.resolve()).as_posix()
                      for _, path, _ in android_prepare.library_files(self.root, manifests))

    def test_library_only_the_pinned_manifest_names_is_downloaded(self):
        catalog = {'libraries': [library('org.lwjgl:lwjgl-glfw:3.4.3', GLFW, 'a' * 40)]}
        pinned = {'libraries': [library('org.lwjgl:lwjgl-glfw:3.4.3', GLFW, 'a' * 40),
                                library('org.lwjgl:lwjgl-freetype:3.4.3', FREETYPE, 'b' * 40)]}
        self.assertEqual(self.paths([catalog, pinned]), [FREETYPE, GLFW])

    def test_shared_library_is_listed_once(self):
        both = {'libraries': [library('org.lwjgl:lwjgl-glfw:3.4.3', GLFW, 'a' * 40)]}
        files = android_prepare.library_files(self.root, [both, both])
        self.assertEqual(len(files), 1)

    def test_manifests_that_disagree_on_a_checksum_are_refused(self):
        one = {'libraries': [library('org.lwjgl:lwjgl-glfw:3.4.3', GLFW, 'a' * 40)]}
        other = {'libraries': [library('org.lwjgl:lwjgl-glfw:3.4.3', GLFW, 'c' * 40)]}
        with self.assertRaises(ValueError):
            android_prepare.library_files(self.root, [one, other])

    def test_library_the_launcher_rules_exclude_is_not_downloaded(self):
        rules = [{'action': 'allow', 'os': {'name': 'definitely-not-this-os'}}]
        manifest = {'libraries': [library('org.lwjgl:lwjgl-freetype:3.4.3', FREETYPE, 'b' * 40, rules)]}
        self.assertEqual(self.paths([manifest]), [])


if __name__ == '__main__':
    unittest.main()
