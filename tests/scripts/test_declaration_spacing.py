"""Whitespace rules must preserve literal bytes, comments and declaration syntax."""

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "scripts"))
from declaration_spacing import ROOT, apply, parser, spaced


class DeclarationSpacingTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        (ROOT / "build/.tmp").mkdir(parents=True, exist_ok=True)

    def assert_spacing(self, language, source, expected):
        before = source.encode()
        result = spaced(before, language)
        self.assertEqual(result, expected.encode())
        self.assertEqual(spaced(result, language), result, "spacing must be idempotent")

        def tokens(node):
            if not node.children:
                return [(node.type, node.text)]
            return [token for child in node.children for token in tokens(child)]

        syntax = parser(language)
        self.assertEqual(tokens(syntax.parse(before).root_node), tokens(syntax.parse(result).root_node))

    def test_dart_arrow_functions_and_switch_expression(self):
        self.assert_spacing("dart", "int a() => switch (1) { _ => 1 };\nint b() => 2;\n",
                            "int a() => switch (1) { _ => 1 };\n\nint b() => 2;\n")

    def test_dart_fields_constructors_getters_external_and_methods(self):
        self.assert_spacing("dart", """class A {
  final int x;
  final int y;
  A(this.x, this.y);
  factory A.zero() = B;
  int get sum => x + y;
  external void run();
  void close() {}
}
""", """class A {
  final int x;
  final int y;

  A(this.x, this.y);

  factory A.zero() = B;

  int get sum => x + y;

  external void run();

  void close() {}
}
""")

    def test_dart_docs_and_annotations_stay_attached(self):
        self.assert_spacing("dart", """class A {
  void a() {} // previous method
  /// Next method.
  /// More information.
  @Deprecated('use a')
  @override
  void b() {}
}
""", """class A {
  void a() {} // previous method

  /// Next method.
  /// More information.
  @Deprecated('use a')
  @override
  void b() {}
}
""")

    def test_dart_multiline_literals_interpolation_and_closures_unchanged(self):
        source = '''String a() => r"""
void looksLikeAFunction() {}
void another() {}
""";
String b() {
  final value = [1].map((n) {
    return '${n.toString()}';
  });
  return '$value';
}
'''
        self.assert_spacing("dart", source, source.replace('""";\nString b', '""";\n\nString b'))

    def test_dart_nested_types_and_extensions(self):
        self.assert_spacing("dart", "class A {}\n/// Operations.\nextension X on A {\n  void a() {}\n  void b() {}\n}\n",
                            "class A {}\n\n/// Operations.\nextension X on A {\n  void a() {}\n\n  void b() {}\n}\n")

    def test_swift_methods_initializers_deinit_and_computed_properties(self):
        self.assert_spacing("swift", """struct A {
  let x: Int
  let y: Int
  init() { x = 1; y = 2 }
  var sum: Int { x + y }
  func a() {}
  let callback = { 1 }
  func b() {}
  deinit {}
}
""", """struct A {
  let x: Int
  let y: Int

  init() { x = 1; y = 2 }

  var sum: Int { x + y }

  func a() {}

  let callback = { 1 }

  func b() {}

  deinit {}
}
""")

    def test_swift_docs_multiline_attributes_and_conditional_compilation(self):
        self.assert_spacing("swift", """#if DEBUG
func a() {}
/// Next method.
@available(
  macOS 13, *
)
func b() {}
#else
func c() {}
#endif
struct A {}
""", """#if DEBUG
func a() {}

/// Next method.
@available(
  macOS 13, *
)
func b() {}
#else
func c() {}
#endif

struct A {}
""")

    def test_swift_raw_multiline_strings_regex_and_comments_unchanged(self):
        source = '''func a() -> String {
  let regex = #/func fake() {}/#
  return #"""
func looksLikeAFunction() {}
func another() {}
"""#
}
/* Next type.
   func notAFunction() {}
*/
struct 中文 {}
'''
        self.assert_spacing("swift", source, source.replace('}\n/* Next', '}\n\n/* Next'))

    def test_swift_protocol_requirements_and_subscripts(self):
        self.assert_spacing("swift", "protocol P {\n  func a()\n  func b()\n}\nstruct A {\n  subscript(i: Int) -> Int { i }\n  func a() {}\n}\n",
                            "protocol P {\n  func a()\n\n  func b()\n}\n\nstruct A {\n  subscript(i: Int) -> Int { i }\n\n  func a() {}\n}\n")

    def test_existing_empty_lines_and_empty_types_unchanged(self):
        for language, source in [("dart", "class A {}\n\nvoid f() {}\n"),
                                 ("swift", "struct A {}\n\nfunc f() {}\n")]:
            with self.subTest(language=language):
                self.assert_spacing(language, source, source)

    def test_rust_trait_signatures_impls_attributes_and_fields(self):
        self.assert_spacing("rust", """trait T {
    fn a(&self);
    fn b(&self) {}
}
#[derive(Clone)]
struct A {
    x: i32,
    y: i32,
}
impl A {
    fn a(&self) {}
    /// Second operation.
    #[inline]
    fn b(&self) {}
}
""", """trait T {
    fn a(&self);

    fn b(&self) {}
}

#[derive(Clone)]
struct A {
    x: i32,
    y: i32,
}

impl A {
    fn a(&self) {}

    /// Second operation.
    #[inline]
    fn b(&self) {}
}
""")

    def test_rust_literals_lifetimes_and_macro_tokens_unchanged(self):
        source = '''fn a<'a>(x: &'a str) -> &'a str {
    let example = r###"
fn looks_like_a_function() {}
fn another() {}
"###;
    assert!(matches!(x, "fn fake() {}"));
    x
}
fn b() {}
'''
        self.assert_spacing("rust", source, source.replace('}\nfn b', '}\n\nfn b'))

    def test_check_is_read_only_and_reports_missing_spacing(self):
        with tempfile.TemporaryDirectory(dir=ROOT / "build/.tmp") as directory:
            file = pathlib.Path(directory) / "probe.dart"
            source = b"void a() {}\nvoid b() {}\n"
            file.write_bytes(source)
            with self.assertRaisesRegex(RuntimeError, "Blank lines required"):
                apply([file], "dart", True)
            self.assertEqual(file.read_bytes(), source)
            self.assertTrue(apply([file], "dart", False))
            self.assertFalse(apply([file], "dart", True))

    def test_parse_error_prevents_all_spacing_writes(self):
        with tempfile.TemporaryDirectory(dir=ROOT / "build/.tmp") as directory:
            good = pathlib.Path(directory) / "good.swift"
            bad = pathlib.Path(directory) / "bad.swift"
            source = b"func a() {}\nfunc b() {}\n"
            good.write_bytes(source)
            bad.write_bytes(b"func broken( {")
            with self.assertRaisesRegex(RuntimeError, "could not be parsed"):
                apply([good, bad], "swift", False)
            self.assertEqual(good.read_bytes(), source)


if __name__ == "__main__":
    unittest.main()
