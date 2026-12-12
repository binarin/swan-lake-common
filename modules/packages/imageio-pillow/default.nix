{ ... }:
{
  # imageio writing uint16 PNGs through Pillow 13, which rejects mode I;16 in
  # fromarray; the added test covers it. A replacing overlay because python
  # packages depend on imageio, and each must build against the fixed one.
  flake.overlays.imageio-pillow = _final: prev: {
    pythonPackagesExtensions = prev.pythonPackagesExtensions ++ [
      (_pythonFinal: pythonPrev: {
        imageio = pythonPrev.imageio.overridePythonAttrs (old: {
          patches = (old.patches or [ ]) ++ [ ./imageio-pillow-uint16.patch ];
          postPatch = (old.postPatch or "") + ''
            cp ${./test_imageio_pillow_uint16.py} tests/test_pillow_uint16.py
          '';
        });
      })
    ];
  };
}
