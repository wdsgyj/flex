"""A release must be reproducible and reject damaged or mixed contents."""
import json
import pathlib
import sys
import tempfile
import unittest
sys.path.insert(0,str(pathlib.Path(__file__).resolve().parents[2]/'scripts'))
from release import archive, file_table, verify

class ReleaseTests(unittest.TestCase):
    def test_reproducible_archive_and_tamper_rejection(self):
        with tempfile.TemporaryDirectory() as d:
            root=pathlib.Path(d);sdk=root/'sdk';(sdk/'dart/lib').mkdir(parents=True)
            data=sdk/'dart/lib/flex.dart';data.write_text('matched release')
            manifest={'version':'1.0.0','platforms':[],'files':file_table(sdk)}
            (sdk/'manifest.json').write_text(json.dumps(manifest))
            a=root/'a.tar.gz';b=root/'b.tar.gz'
            archive(sdk,a);verify(a)
            import os
            os.utime(data,(100,100))
            archive(sdk,b)
            self.assertEqual(a.read_bytes(),b.read_bytes())
            data.write_text('mismatched next build')
            archive(sdk,b)
            with self.assertRaisesRegex(AssertionError,'missing, changed or extra'):verify(b)

if __name__=='__main__':unittest.main()
