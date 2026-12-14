"""VODsmith: build a layered thumbnail document in Krita.

Run headless by `kritarunner -s vodsmith_layout` (see src/thumb/kra.rs). The job
is one JSON file whose path is in VODSMITH_KRA_JOB:

    {
      "output": "/path/out.kra", "name": "series_ep03",
      "width": 1920, "height": 1080,
      "background": [16, 16, 20, 255],
      "layers": [                      # bottom to top
        {"kind": "paint",  "name": "EQ0001.jpg", "raw": "/path/a.bgra"},   # width*height*4, B G R A
        {"kind": "vector", "name": "number", "svg": "<svg ...>"}
      ],
      "result": "/path/result.json"    # {"ok": true, ...} or {"ok": false, "error": ...}
    }

The document is 8-bit RGBA at 72 dpi, so one SVG user unit is one pixel.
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
    width, height = int(job["width"]), int(job["height"])
    doc = app.createDocument(width, height, job["name"], "RGBA", "U8", "", 72.0)
    if doc is None:
        raise RuntimeError("Krita could not create a %dx%d document" % (width, height))
    doc.setBatchmode(True)
    try:
        root = doc.rootNode()
        base = root.childNodes()[0]
        base.setName("Background")
        r, g, b, a = job["background"]
        base.setPixelData(bytes([b, g, r, a]) * (width * height), 0, 0, width, height)
        above = base
        for spec in job["layers"]:
            if spec["kind"] == "paint":
                with open(spec["raw"], "rb") as f:
                    raw = f.read()
                if len(raw) != width * height * 4:
                    raise RuntimeError(
                        "layer %r is %d bytes, the document needs %d"
                        % (spec["name"], len(raw), width * height * 4)
                    )
                node = doc.createNode(spec["name"], "paintlayer")
                node.setPixelData(raw, 0, 0, width, height)
            elif spec["kind"] == "vector":
                node = doc.createVectorLayer(spec["name"])
                root.addChildNode(node, above)
                node.addShapesFromSvg(spec["svg"])
                above = node
                continue
            else:
                raise RuntimeError("unknown layer kind %r" % spec["kind"])
            root.addChildNode(node, above)
            above = node
        doc.refreshProjection()
        if not doc.saveAs(job["output"]):
            raise RuntimeError("Krita could not save " + job["output"])
        return {"ok": True, "layers": len(root.childNodes())}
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
