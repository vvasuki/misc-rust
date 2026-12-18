# land-overlay

Demarcate a measured strip of an FMB parcel and emit Google Earth / Google My
Maps KML, a standalone Leaflet preview (Google satellite tiles) and a JSON
geometry dump.

Input is the coordinate table printed on an FMB (Bhū-kamata paṭam) sketch: one
row per vertex with `lat,lon,easting,northing` in WGS-84 / UTM (FMBs print
both). The strip is measured from a chosen boundary side and bounded by a line
parallel to that side, sized to the requested acreage (bisection on the offset
width). This is a **desk demarcation**, not a licensed survey.

## Usage

```sh
cargo run --release -- \
  --vertices examples/sample-fmb.csv \
  --acres 3.0 --from-side 2 \
  --out /tmp/sample-parcel --title "Sample Parcel"
```

| Flag | Meaning |
|---|---|
| `--vertices PATH` | CSV rows `lat,lon,easting,northing` (optional header, `#` comments) |
| `--acres F` | strip area in acres |
| `--from-side N` | 1-based side (vertex N → N+1) the strip is measured from |
| `--out PREFIX` | writes `PREFIX.kml`, `PREFIX.html`, `PREFIX.json` |
| `--title STR` | overlay/document title |
| `--no-html`, `--no-kml` | skip an output |

Vertices may be clockwise or counter-clockwise; side numbering always refers
to the order given.

## Example

`examples/sample-fmb.csv` is a synthetic 5-vertex parcel (~6.37 ac). Taking
3.00 ac from side 2 (the west edge P2–P3) carves a parallel-offset strip
with exact 3.000 ac UTM shoelace area and prints both the UTM shoelace area
and a spherical (authalic-radius) check.

The KML imports directly into Google My Maps (Create new map → Import) or
Google Earth.

## Notes

- The lat/lon ↔ UTM fit is a least-squares affine map through the FMB
  vertices. The fit centres the UTM coordinates before solving: the raw
  values are ~1.5e6, so building normal equations directly is
  catastrophically ill-conditioned.
- Rural satellite imagery can be offset a few metres; field-verify corners
  before adopting them in a subdivision sketch.
