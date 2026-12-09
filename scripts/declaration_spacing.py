"""Add declaration spacing that SDK formatters preserve but do not create.

Kotlin's ktfmt already creates these gaps. Syntax trees keep comments, attributes,
multiline literals, closures and function bodies out of the whitespace edits.
"""

import importlib
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

from build_support import ROOT, build_lock

PACKAGES = ["tree-sitter==0.27.0", "tree-sitter-dart==0.1.0", "tree-sitter-swift==0.7.4",
            "tree-sitter-rust==0.24.2"]
PARSERS = {}
CONTAINERS = {
    "program", "source_file", "class_body", "enum_body", "extension_body",
    "mixin_body", "protocol_body", "declaration_list",
}
COMMENTS = {"comment", "multiline_comment", "documentation_comment", "line_comment", "block_comment"}
DART_DECLARATIONS = {
    "class_definition", "enum_declaration", "extension_declaration", "mixin_declaration",
    "extension_type_declaration", "type_alias", "function_signature", "method_signature",
}
SWIFT_DECLARATIONS = {
    "class_declaration", "protocol_declaration", "function_declaration",
    "protocol_function_declaration", "init_declaration", "deinit_declaration",
    "subscript_declaration", "typealias_declaration",
}
RUST_DECLARATIONS = {
    "function_item", "function_signature_item", "struct_item", "enum_item", "union_item",
    "trait_item", "impl_item", "type_item", "macro_definition",
}


def parser(language):
    if language in PARSERS:
        return PARSERS[language]
    cache = ROOT / "build/tools/declaration-parser"
    stamp = json.dumps([sys.implementation.cache_tag, sys.platform, *PACKAGES])
    with build_lock("format-parser"):
        marker = cache / "version.json"
        if not marker.is_file() or marker.read_text() != stamp:
            cache.parent.mkdir(parents=True, exist_ok=True)
            with tempfile.TemporaryDirectory(prefix=".declaration-parser-", dir=cache.parent) as directory:
                staged = pathlib.Path(directory) / "packages"
                subprocess.run([
                    sys.executable, "-B", "-m", "pip", "install", "--disable-pip-version-check",
                    "--no-cache-dir", "--no-compile", "--only-binary=:all:", "--no-deps",
                    "--target", str(staged), *PACKAGES,
                ], check=True, env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
                (staged / "version.json").write_text(stamp)
                if cache.exists():
                    shutil.rmtree(cache)
                staged.replace(cache)
    sys.path.insert(0, str(cache))
    tree_sitter = importlib.import_module("tree_sitter")
    grammar = importlib.import_module("tree_sitter_" + language)
    result = tree_sitter.Parser(tree_sitter.Language(grammar.language()))
    PARSERS[language] = result
    return result


def needs_spacing(node, language):
    if language == "rust":
        return node.type in RUST_DECLARATIONS or (
            node.type == "mod_item"
            and any(child.type == "declaration_list" for child in node.named_children)
        )
    if language == "swift":
        return node.type in SWIFT_DECLARATIONS or (
            node.type == "property_declaration"
            and any(child.type == "computed_property" for child in node.named_children)
        )
    return node.type in DART_DECLARATIONS or (
        node.type == "declaration"
        and any(child.type.endswith("_signature") for child in node.named_children)
    )


def spaced(source, language):
    """Return bytes with blank lines inserted only at declaration boundaries."""
    root = parser(language).parse(source).root_node
    if root.has_error:
        raise RuntimeError(f"{language} syntax could not be parsed; declaration spacing was not applied")
    lines = source.splitlines(keepends=True)
    insertions = set()

    def visit(node):
        if node.type in CONTAINERS:
            previous = None
            previous_spaced = False
            leading = None
            for child in node.named_children:
                if child.type in COMMENTS or child.type in {"annotation", "attribute_item"}:
                    # An end-of-line comment belongs to the previous declaration.
                    if previous is not None and child.start_point.row == previous.end_point.row:
                        previous = child
                    elif leading is None:
                        leading = child
                    continue
                if child.type == "function_body":
                    # Dart represents a signature and its body as sibling nodes.
                    previous = child
                    continue
                if child.type == "directive":
                    previous = child if child.text.startswith(b"#endif") else None
                    previous_spaced = False
                    leading = None
                    continue
                current_spaced = needs_spacing(child, language)
                first = leading or child
                row = first.start_point.row
                if (previous is not None and (current_spaced or previous_spaced)
                        and previous.end_point.row < row and row > 0
                        and lines[row - 1].strip()):
                    insertions.add(row)
                previous = child
                previous_spaced = current_spaced
                leading = None
        for child in node.named_children:
            visit(child)

    visit(root)
    return b"".join((b"\n" if index in insertions else b"") + line
                    for index, line in enumerate(lines))


def apply(files, language, check):
    changes = []
    for path in files:
        source = path.read_bytes()
        try:
            result = spaced(source, language)
        except RuntimeError as error:
            raise RuntimeError(f"{path}: {error}") from error
        if result != source:
            changes.append((path, result))
    if check and changes:
        raise RuntimeError("Blank lines required between declarations:\n" + "\n".join(
            str(path.relative_to(ROOT)) for path, _ in changes))
    for path, result in changes:
        path.write_bytes(result)
    return bool(changes)
