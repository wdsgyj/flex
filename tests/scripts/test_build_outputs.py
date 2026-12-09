"""Artifact retention must never mix failed builds with current symbol sets."""
import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0,str(pathlib.Path(__file__).resolve().parents[2]/'scripts'))
from build_support import latest_outputs


class BuildOutputsTests(unittest.TestCase):
    def test_success_replaces_whole_set_and_failure_preserves_it(self):
        with tempfile.TemporaryDirectory() as directory:
            output=pathlib.Path(directory)
            (output/'android').mkdir()
            (output/'android/obsolete.apk').write_text('old')
            for failed in [True,False]:
                try:
                    with latest_outputs(['android','symbols/android'],destination=output) as staging:
                        (staging/'android/runtime.aar').write_text('new')
                        (staging/'symbols/android/runtime.so').write_text('matching symbols')
                        if failed:raise RuntimeError('compiler or validation failed')
                except RuntimeError:
                    self.assertTrue(failed)
                self.assertEqual((output/'android/obsolete.apk').exists(),failed)
                self.assertEqual((output/'android/runtime.aar').exists(),not failed)
                self.assertEqual((output/'symbols/android/runtime.so').exists(),not failed)
                self.assertFalse(staging.exists())


if __name__=='__main__':unittest.main()
