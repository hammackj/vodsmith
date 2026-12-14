"""VODsmith: add a frame as a paint layer to a Krita document.

Run headless by `kritarunner -s vodsmith_thumb` (see crates/vodsmith-media/src/kra.rs):

    QT_QPA_PLATFORM=offscreen kritarunner -s vodsmith_thumb

The module must be on PYTHONPATH. kritarunner calls `__main__`. The job is
described by one JSON file whose path is in VODSMITH_KRA_JOB:

    {
      "input":   "/path/in.kra",       # the document to open (already has its number edited)
      "output":  "/path/out.kra",      # where to save it
      "raw":     "/path/frame.bgra",   # width*height*4 bytes, B G R A, row after row
      "layer_name": "EQ000053.jpg",    # name of the new layer
      "above_index": 7,                # top-level layer to insert above, counted from the top
      "above_name": "EQ000052.jpg",    # its name (checked; the name is searched when it differs)
      "result":  "/path/result.json"   # written last: {"ok": true, ...} or {"ok": false, "error": ...}
    }

What does NOT work in Krita 6.0.4's Python API: editing the text of a vector
text layer (Shape objects only offer toSvg(), remove() and
addShapesFromSvg(), and the SVG of a text shape loses its position). The
episode number is therefore changed in the .kra ZIP by Rust before this runs.
Krita's own `Document.exportImage` is not used either: Rust encodes the JPG
from the `mergedimage.png` that `saveAs` writes into the .kra, so it can lower
the quality until the file fits in 2 MB.
"""

import json
import os
import traceback

from krita import Krita


def _write_result(path, payload):
    tmp = path + ".tmp"
    with open(tmp, "w") as f:
        json.dump(payload, f)
    os.replace(tmp, path)


def _run(job):
    app = Krita.instance()
    app.setBatchmode(True)
    doc = app.openDocument(job["input"])
    if doc is None:
        raise RuntimeError("Krita could not open " + job["input"])
    # Without this, saving or exporting can block on a dialog.
    doc.setBatchmode(True)
    try:
        width, height = doc.width(), doc.height()
        if doc.colorModel() != "RGBA" or doc.colorDepth() != "U8":
            raise RuntimeError(
                "the template is %s %s; only 8-bit RGBA documents are supported"
                % (doc.colorModel(), doc.colorDepth())
            )
        with open(job["raw"], "rb") as f:
            raw = f.read()
        if len(raw) != width * height * 4:
            raise RuntimeError(
                "frame is %d bytes, the document needs %d (%dx%d)"
                % (len(raw), width * height * 4, width, height)
            )

        root = doc.rootNode()
        nodes = root.childNodes()  # bottom to top
        count = len(nodes)
        above = None
        idx = count - 1 - int(job["above_index"])
        if 0 <= idx < count and nodes[idx].name() == job["above_name"]:
            above = nodes[idx]
        else:
            # The document changed since maindoc.xml was read: search by name,
            # topmost first.
            for node in reversed(nodes):
                if node.name() == job["above_name"]:
                    above = node
                    break
        if above is None:
            raise RuntimeError("layer %r not found" % job["above_name"])

        layer = doc.createNode(job["layer_name"], "paintlayer")
        layer.setPixelData(raw, 0, 0, width, height)
        root.addChildNode(layer, above)
        doc.refreshProjection()
        doc.setActiveNode(layer)

        if not doc.saveAs(job["output"]):
            raise RuntimeError("Krita could not save " + job["output"])
        return {"ok": True, "width": width, "height": height, "layers": count + 1}
    finally:
        doc.close()


def __main__(*args):
    path = os.environ.get("VODSMITH_KRA_JOB")
    if not path:
        raise SystemExit("VODSMITH_KRA_JOB is not set")
    with open(path) as f:
        job = json.load(f)
    try:
        payload = _run(job)
    except Exception as e:  # noqa: BLE001 - reported to Rust through the result file
        payload = {"ok": False, "error": str(e), "trace": traceback.format_exc()}
    _write_result(job["result"], payload)
