# /// script
# requires-python = "==3.12.*"
# dependencies = ["pydantic==2.14.4"]
# ///
"""Render an Archive.org item's file list, `<item>_files.xml`, as records.

A Filestore converter (DESIGN.md §12.1). Register it with

    filestore converter add --catalog CAT --name ia-files --version 2 < ia_files.py

and ask a Verify to render a file list with it. Filestore has `uv`
prepare the script's environment from the metadata above and runs the
stored text with the environment's interpreter: the file is open on
descriptor 3, which this reads as `/dev/fd/3`, and the only argument is
the converter's configuration as JSON text. It takes no settings, so
that is `{}`.

It prints one JSON record per `<file>` element, in document order, after
validating every one against the `File` model; any error exits with a
message on standard error and prints no records. The checksums an item
lists are copied as they are: checking them against the files is a
linker's business, not this converter's.

Its dependencies and its Python version are pinned above: neither is
part of a converter's identity in Filestore, so a converter that let
them float could render other records on another host. (Version 1 of
the documented example did not pin Python.)
"""

import json
import sys
import xml.etree.ElementTree as ET

from pydantic import BaseModel, ConfigDict


class File(BaseModel):
    """One `<file>` of the list: its attributes, the elements every item
    has, and any other element by its tag."""

    model_config = ConfigDict(extra="forbid")

    name: str
    source: str
    format: str | None = None
    original: str | None = None
    mtime: int | None = None
    size: int | None = None
    md5: str | None = None
    crc32: str | None = None
    sha1: str | None = None
    other: dict[str, str] | None = None


KNOWN = {"format", "original", "mtime", "size", "md5", "crc32", "sha1"}


def record(element: ET.Element) -> File:
    fields: dict[str, str] = {}
    for child in element:
        if child.tag in fields:
            raise ValueError(f"<file name={element.get('name')!r}> has more than one <{child.tag}>")
        fields[child.tag] = (child.text or "").strip()
    other = {tag: text for tag, text in fields.items() if tag not in KNOWN} or None
    known = {tag: text for tag, text in fields.items() if tag in KNOWN}
    return File(name=element.get("name"), source=element.get("source"), other=other, **known)


def main() -> None:
    settings = json.loads(sys.argv[1]) if len(sys.argv) > 1 else {}
    if settings != {}:
        sys.exit(f"ia_files takes no settings, not {sys.argv[1]}")
    root = ET.parse("/dev/fd/3").getroot()
    if root.tag != "files":
        sys.exit(f"not an Archive.org file list: the root element is <{root.tag}>, not <files>")
    files = [record(f) for f in root.findall("file")]
    for f in files:
        print(json.dumps(f.model_dump(exclude_none=True), ensure_ascii=False))


if __name__ == "__main__":
    main()
