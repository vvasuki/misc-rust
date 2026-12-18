//! land-overlay: demarcate part of an FMB parcel and emit map overlays.
//!
//! Input is the FMB (Bhu-kamata paṭam) coordinate table: one row per vertex
//! with `lat,lon,easting,northing` in WGS-84 / UTM (the FMB prints both).
//! The tool computes the polygon, then carves off a strip of a requested
//! area measured from a given boundary side, and writes:
//!
//!   PREFIX.kml   – Google Earth / Google My Maps overlay (whole parcel,
//!                  strip, remainder, vertex points)
//!   PREFIX.html  – standalone Leaflet preview on Google satellite tiles
//!   PREFIX.json  – rings (lon/lat), areas, cut geometry
//!
//! Usage:
//!   land-overlay --vertices sample-fmb.csv --acres 3.0 --from-side 2 --out /tmp/sample \
//!                [--title "Sample Parcel"] [--no-html] [--no-kml]
//!
//! `--from-side N` is the 1-based side (vertex N -> N+1) from which the strip
//! is measured; the strip is bounded by a line parallel to that side, offset
//! into the polygon, sized to the requested acreage.
//!
//! Caveat: a desk demarcation from FMB coordinates, not a licensed survey.

use std::env;
use std::fs;
use std::path::PathBuf;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const ACRE_M2: f64 = 4_046.856_422_4;

macro_rules! bail {
    ($($t:tt)*) => { return Err(Box::<dyn std::error::Error>::from(format!($($t)*))) };
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Vertex {
    lat: f64,
    lon: f64,
    e: f64,
    n: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct P {
    x: f64,
    y: f64,
}

impl P {
    fn new(x: f64, y: f64) -> Self {
        P { x, y }
    }
    fn sub(self, o: P) -> P {
        P::new(self.x - o.x, self.y - o.y)
    }
    fn add(self, o: P) -> P {
        P::new(self.x + o.x, self.y + o.y)
    }
    fn mul(self, k: f64) -> P {
        P::new(self.x * k, self.y * k)
    }
    fn dot(self, o: P) -> f64 {
        self.x * o.x + self.y * o.y
    }
    fn norm(self) -> f64 {
        self.dot(self).sqrt()
    }
    fn unit(self) -> P {
        let n = self.norm();
        if n == 0.0 {
            P::new(0.0, 0.0)
        } else {
            self.mul(1.0 / n)
        }
    }
    fn dist(self, o: P) -> f64 {
        self.sub(o).norm()
    }
}

/// Signed (shoelace) area in square metres; positive for counter-clockwise.
fn signed_area(poly: &[P]) -> f64 {
    let mut s = 0.0;
    for i in 0..poly.len() {
        let j = (i + 1) % poly.len();
        s += poly[i].x * poly[j].y - poly[j].x * poly[i].y;
    }
    s / 2.0
}

fn area(poly: &[P]) -> f64 {
    signed_area(poly).abs()
}

fn centroid(poly: &[P]) -> P {
    let a = signed_area(poly);
    if a.abs() < 1e-9 {
        let mut c = P::default();
        for p in poly {
            c = c.add(*p);
        }
        return c.mul(1.0 / poly.len() as f64);
    }
    let mut cx = 0.0;
    let mut cy = 0.0;
    for i in 0..poly.len() {
        let j = (i + 1) % poly.len();
        let cross = poly[i].x * poly[j].y - poly[j].x * poly[i].y;
        cx += (poly[i].x + poly[j].x) * cross;
        cy += (poly[i].y + poly[j].y) * cross;
    }
    P::new(cx / (6.0 * a), cy / (6.0 * a))
}

/// Sutherland–Hodgman clip of a simple polygon by the half-plane
/// `dot(p - line_pt, normal) <= 0`.
fn clip_halfplane(poly: &[P], line_pt: P, normal: P) -> Vec<P> {
    let s = |p: P| (p.sub(line_pt)).dot(normal);
    let mut out: Vec<P> = Vec::with_capacity(poly.len() + 2);
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        let sa = s(a);
        let sb = s(b);
        let a_in = sa <= 0.0;
        let b_in = sb <= 0.0;
        if a_in {
            out.push(a);
        }
        if a_in != b_in {
            let t = sa / (sa - sb);
            out.push(a.add(b.sub(a).mul(t)));
        }
    }
    out
}

/// Solve a 3x3 linear system by Gaussian elimination with partial pivoting.
fn solve3(mut m: [[f64; 3]; 3], mut b: [f64; 3]) -> Option<[f64; 3]> {
    for col in 0..3 {
        let mut piv = col;
        for r in col + 1..3 {
            if m[r][col].abs() > m[piv][col].abs() {
                piv = r;
            }
        }
        if m[piv][col].abs() < 1e-12 {
            return None;
        }
        if piv != col {
            m.swap(piv, col);
            b.swap(piv, col);
        }
        let d = m[col][col];
        for c in col..3 {
            m[col][c] /= d;
        }
        b[col] /= d;
        for r in 0..3 {
            if r == col {
                continue;
            }
            let f = m[r][col];
            if f == 0.0 {
                continue;
            }
            for c in col..3 {
                m[r][c] -= f * m[col][c];
            }
            b[r] -= f * b[col];
        }
    }
    Some(b)
}

/// Least-squares affine fit `value = a*easting + b*northing + c`.
///
/// The raw UTM values are ~1.5e6, which makes the normal equations
/// catastrophically ill-conditioned; centre them first and fold the shift
/// back into the constant term.
fn affine_fit(verts: &[Vertex], pick: impl Fn(&Vertex) -> f64) -> [f64; 3] {
    let n = verts.len() as f64;
    let e0 = verts.iter().map(|v| v.e).sum::<f64>() / n;
    let n0 = verts.iter().map(|v| v.n).sum::<f64>() / n;
    let mut ata = [[0.0f64; 3]; 3];
    let mut atb = [0.0f64; 3];
    for v in verts {
        let row = [v.e - e0, v.n - n0, 1.0];
        let y = pick(v);
        for i in 0..3 {
            for j in 0..3 {
                ata[i][j] += row[i] * row[j];
            }
            atb[i] += row[i] * y;
        }
    }
    let c = solve3(ata, atb).expect("degenerate vertices: cannot fit affine UTM->lat/lon");
    [c[0], c[1], c[2] - c[0] * e0 - c[1] * n0]
}

fn apply_fit(c: [f64; 3], p: P) -> f64 {
    c[0] * p.x + c[1] * p.y + c[2]
}

fn parse_vertices(path: &PathBuf) -> Result<Vec<Vertex>> {
    let text = fs::read_to_string(path)?;
    let mut verts = Vec::new();
    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split([',', '\t', ';']).map(str::trim).collect();
        if parts.len() < 4 {
            bail!(
                "line {}: expected `lat,lon,easting,northing`, got {:?}",
                lineno + 1,
                line
            );
        }
        let nums: std::result::Result<Vec<f64>, _> =
            parts.iter().take(4).map(|s| s.parse::<f64>()).collect();
        let nums = match nums {
            Ok(n) => n,
            Err(_) => {
                if lineno == 0 {
                    continue; // header row
                }
                bail!("line {}: cannot parse numbers in {:?}", lineno + 1, line);
            }
        };
        verts.push(Vertex {
            lat: nums[0],
            lon: nums[1],
            e: nums[2],
            n: nums[3],
        });
    }
    if verts.len() < 3 {
        bail!("need at least 3 vertices, got {}", verts.len());
    }
    Ok(verts)
}

struct Demarcation {
    whole: Vec<P>,
    strip: Vec<P>,
    remainder: Vec<P>,
    side: usize,
    offset_m: f64,
    cut: (P, P),
    clat: [f64; 3],
    clon: [f64; 3],
    residual_m: f64,
}

fn demarcate(verts: &[Vertex], acres: f64, side: usize) -> Result<Demarcation> {
    let n_v = verts.len();
    if side == 0 || side > n_v {
        bail!("--from-side must be 1..={}", n_v);
    }
    let mut whole: Vec<P> = verts.iter().map(|v| P::new(v.e, v.n)).collect();
    // FMB tables are often clockwise; the clipping below expects CCW, so
    // reverse and remap the side index (a side is an undirected edge, so the
    // original vertex N -> N+1 edge sits at reversed index n_v - N - 1).
    let was_cw = signed_area(&whole) < 0.0;
    if was_cw {
        whole.reverse();
    }
    let side_idx = if was_cw {
        (n_v - side - 1) % n_v
    } else {
        side - 1
    };
    let p0 = whole[side_idx];
    let p1 = whole[(side_idx + 1) % n_v];
    let d = p1.sub(p0).unit();
    let mut n = P::new(d.y, -d.x);
    let mid = p0.add(p1).mul(0.5);
    let c = centroid(&whole);
    if n.dot(c.sub(mid)) < 0.0 {
        n = n.mul(-1.0); // point into the polygon
    }

    let target = acres * ACRE_M2;
    let total = area(&whole);
    if target >= total {
        bail!(
            "requested {:.3} ac >= whole parcel {:.3} ac",
            acres,
            total / ACRE_M2
        );
    }

    let max_w = whole
        .iter()
        .map(|p| p.sub(p0).dot(n))
        .fold(f64::MIN, f64::max);
    let strip_at = |w: f64| -> Vec<P> {
        let line_pt = p0.add(n.mul(w));
        clip_halfplane(&whole, line_pt, n)
    };
    // Bisection on the offset width.
    let (mut lo, mut hi) = (0.0f64, max_w);
    for _ in 0..100 {
        let m = (lo + hi) / 2.0;
        if area(&strip_at(m)) < target {
            lo = m;
        } else {
            hi = m;
        }
    }
    let w = (lo + hi) / 2.0;
    let strip = strip_at(w);
    let rem = clip_halfplane(&whole, p0.add(n.mul(w)), n.mul(-1.0));
    // Cut line intersections with the parcel boundary.
    let s = |p: P| p.sub(p0).dot(n) - w;
    let mut hits: Vec<P> = Vec::new();
    for i in 0..n_v {
        let a = whole[i];
        let b = whole[(i + 1) % n_v];
        let (sa, sb) = (s(a), s(b));
        if (sa < 0.0) != (sb < 0.0) {
            let t = sa / (sa - sb);
            hits.push(a.add(b.sub(a).mul(t)));
        }
    }
    hits.sort_by(|a, b| {
        a.sub(p0)
            .dot(d)
            .partial_cmp(&b.sub(p0).dot(d))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    if hits.len() < 2 {
        bail!("could not determine the cut line endpoints");
    }
    let cut = (hits[0], hits[hits.len() - 1]);

    let clat = affine_fit(verts, |v| v.lat);
    let clon = affine_fit(verts, |v| v.lon);
    let mut residual = 0.0f64;
    for v in verts {
        let p = P::new(v.e, v.n);
        let dlat = (apply_fit(clat, p) - v.lat).abs() * 110_574.0;
        let dlon = (apply_fit(clon, p) - v.lon).abs() * 108_300.0;
        residual = residual.max(dlat).max(dlon);
    }
    Ok(Demarcation {
        whole,
        strip,
        remainder: rem,
        side,
        offset_m: w,
        cut,
        clat,
        clon,
        residual_m: residual,
    })
}

impl Demarcation {
    fn latlon(&self, p: P) -> (f64, f64) {
        (apply_fit(self.clat, p), apply_fit(self.clon, p))
    }
    fn ring_ll(&self, poly: &[P]) -> Vec<(f64, f64)> {
        poly.iter().map(|p| self.latlon(*p)).collect()
    }
}

/// Spherical polygon area (m²) from a lat/lon ring. Uses the IUGG authalic
/// radius (6,371,007.2 m), not Google's equatorial 6,378,137 m (which
/// overstates small areas by ~0.22%). Independent of the UTM ↔ lat/lon
/// affine fit; residual difference is FMB lat/lon rounding (~6 dp).
fn geodesic_area_m2(ring: &[(f64, f64)]) -> f64 {
    let r = 6_371_007.2;
    let mut sum = 0.0;
    for i in 0..ring.len() {
        let (lat1, lon1) = ring[i];
        let (lat2, lon2) = ring[(i + 1) % ring.len()];
        let dlon = (lon2 - lon1).to_radians();
        sum += dlon * (2.0 + lat1.to_radians().sin() + lat2.to_radians().sin());
    }
    (sum * r * r / 2.0).abs()
}

fn geodesic_area_acres(ring: &[(f64, f64)]) -> f64 {
    geodesic_area_m2(ring) / ACRE_M2
}

/// `12141` -> `12,141` (for display only).
fn thousands(n: f64) -> String {
    let s = format!("{n:.0}");
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn kml_ring(points: &[(f64, f64)]) -> String {
    let mut s = String::new();
    for (lat, lon) in points.iter().chain(points.first()) {
        s.push_str(&format!("{lon:.6},{lat:.6},0 "));
    }
    format!("<outerBoundaryIs><LinearRing><coordinates>{s}</coordinates></LinearRing></outerBoundaryIs>")
}

fn write_kml(d: &Demarcation, verts: &[Vertex], title: &str, path: &std::path::Path) -> Result<()> {
    let whole = d.ring_ll(&d.whole);
    let strip = d.ring_ll(&d.strip);
    let rem = d.ring_ll(&d.remainder);
    let rem_ac = area(&d.remainder) / ACRE_M2;
    let strip_geo_ac = geodesic_area_acres(&strip);
    let corners: Vec<String> = strip
        .iter()
        .map(|(lat, lon)| format!("{lat:.6},{lon:.6}"))
        .collect();
    let strip_desc = format!(
        "Uniform {:.2} m offset from side {}; {:.3} ac ({} m²) by UTM shoelace, {:.3} ac by spherical (authalic R) check. Corners: {}. Indicative — not a licensed survey.",
        d.offset_m,
        d.side,
        area(&d.strip) / ACRE_M2,
        thousands(area(&d.strip)),
        strip_geo_ac,
        corners.join(" · ")
    );
    let mut pts = String::new();
    for (i, v) in verts.iter().enumerate() {
        pts.push_str(&format!(
            "    <Placemark><name>P{}</name><description>{:.6}, {:.6} (E {:.1}, N {:.1})</description><Point><coordinates>{:.6},{:.6},0</coordinates></Point></Placemark>\n",
            i + 1,
            v.lat,
            v.lon,
            v.e,
            v.n,
            v.lon,
            v.lat
        ));
    }
    let kml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<kml xmlns="http://www.opengis.net/kml/2.2">
<Document>
  <name>{title}</name>
  <description>Desk demarcation from FMB coordinates (WGS-84 / UTM). Not a licensed survey.</description>
  <Style id="whole"><LineStyle><color>ff0000ff</color><width>3</width></LineStyle><PolyStyle><fill>0</fill></PolyStyle></Style>
  <Style id="strip"><LineStyle><color>ff0000ff</color><width>4</width></LineStyle><PolyStyle><color>4d00ffff</color><fill>1</fill></PolyStyle></Style>
  <Style id="rest"><LineStyle><color>ff888888</color><width>2</width></LineStyle><PolyStyle><color>33888888</color><fill>1</fill></PolyStyle></Style>
  <Folder><name>Whole parcel</name>
    <Placemark><name>{title} — whole {whole_ac:.3} ac</name><styleUrl>#whole</styleUrl><Polygon><tessellate>1</tessellate>{whole_ring}</Polygon></Placemark>
  </Folder>
  <Folder><name>Demarcated strip</name>
    <Placemark><name>Measured strip {strip_ac:.3} ac (from side {side})</name><description><![CDATA[{strip_desc}]]></description><styleUrl>#strip</styleUrl><Polygon><tessellate>1</tessellate>{strip_ring}</Polygon></Placemark>
  </Folder>
  <Folder><name>Remainder</name>
    <Placemark><name>Remainder {rem_ac:.3} ac</name><styleUrl>#rest</styleUrl><Polygon><tessellate>1</tessellate>{rem_ring}</Polygon></Placemark>
  </Folder>
  <Folder><name>FMB vertices</name>
{pts}  </Folder>
</Document>
</kml>
"#,
        title = title,
        whole_ac = area(&d.whole) / ACRE_M2,
        strip_ac = area(&d.strip) / ACRE_M2,
        side = d.side,
        strip_desc = strip_desc,
        whole_ring = kml_ring(&whole),
        strip_ring = kml_ring(&strip),
        rem_ring = kml_ring(&rem),
        pts = pts,
    );
    fs::write(path, kml)?;
    Ok(())
}

fn js_ring(points: &[(f64, f64)]) -> String {
    let mut s = String::from("[");
    for (lat, lon) in points.iter().chain(points.first()) {
        s.push_str(&format!("[{lat:.6},{lon:.6}],"));
    }
    s.pop();
    s.push(']');
    s
}

fn write_html(
    d: &Demarcation,
    verts: &[Vertex],
    title: &str,
    path: &std::path::Path,
) -> Result<()> {
    let verts_js: Vec<String> = verts
        .iter()
        .map(|v| format!("[{:.6},{:.6}]", v.lat, v.lon))
        .collect();
    let strip_ll = d.ring_ll(&d.strip);
    let center_lon = strip_ll.iter().map(|(_, lon)| lon).sum::<f64>() / strip_ll.len() as f64;
    let corners_js: Vec<String> = strip_ll
        .iter()
        .map(|(lat, lon)| {
            let dir = if *lon < center_lon { "left" } else { "right" };
            format!("[{lat:.6},{lon:.6},\"{lat:.6}, {lon:.6}\",\"{dir}\"]")
        })
        .collect();
    let sc = centroid(&d.strip);
    let (sc_lat, sc_lon) = d.latlon(sc);
    let strip_ac = area(&d.strip) / ACRE_M2;
    let html = HTML_TEMPLATE
        .replace("__TITLE__", title)
        .replace("__WHOLE__", &js_ring(&d.ring_ll(&d.whole)))
        .replace("__STRIP__", &js_ring(&strip_ll))
        .replace("__REST__", &js_ring(&d.ring_ll(&d.remainder)))
        .replace("__VERTS__", &format!("[{}]", verts_js.join(",")))
        .replace("__CORNERS__", &format!("[{}]", corners_js.join(",")))
        .replace("__STRIP_CENTER__", &format!("[{sc_lat:.6},{sc_lon:.6}]"))
        .replace("__AREA_LABEL__", &format!("{strip_ac:.2} ac"))
        .replace("__AREA__", &format!("{strip_ac:.2}"))
        .replace("__AREA_M2__", &thousands(area(&d.strip)))
        .replace(
            "__CENTER__",
            &format!(
                "[{:.6},{:.6}]",
                0.5 * (d.latlon(d.whole[0]).0 + d.latlon(d.whole[2]).0),
                0.5 * (d.latlon(d.whole[0]).1 + d.latlon(d.whole[2]).1),
            ),
        );
    fs::write(path, html)?;
    Ok(())
}

const HTML_TEMPLATE: &str = r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>__TITLE__ — parcel overlay</title>
<meta name="viewport" content="width=device-width,initial-scale=1">
<link rel="stylesheet" href="https://unpkg.com/leaflet@1.9.4/dist/leaflet.css">
<style>html,body{height:100%;margin:0;font-family:sans-serif} #map{height:100%} .hdr{position:absolute;z-index:1000;top:8px;left:50px;background:#fffc;padding:6px 10px;border-radius:6px;font-size:13px} .coord{background:#ffffffe6;border:0;box-shadow:0 0 3px #0006;font-size:11px;padding:1px 4px;white-space:nowrap} .area{background:#ffffffe6;border:0;box-shadow:0 0 4px #0009;font-size:14px;font-weight:700;color:#b00;padding:2px 6px} .leaflet-tooltip.coord:before,.leaflet-tooltip.area:before{display:none}</style>
</head><body>
<div class="hdr"><b>__TITLE__</b> — yellow: <b>__AREA__ ac</b> (<b>__AREA_M2__ m²</b>) mortgaged strip; red outline: whole parcel. Corner coordinates are WGS-84.</div>
<div id="map"></div>
<script src="https://unpkg.com/leaflet@1.9.4/dist/leaflet.js"></script>
<script>
const whole = __WHOLE__;
const strip = __STRIP__;
const rest = __REST__;
const verts = __VERTS__;
const corners = __CORNERS__;
const map = L.map('map').setView(__CENTER__, 17);
const google = L.tileLayer('https://mt1.google.com/vt/lyrs=y&x={x}&y={y}&z={z}', {maxZoom: 20, attribution: 'Imagery &copy; Google'}).addTo(map);
const esri = L.tileLayer('https://server.arcgisonline.com/ArcGIS/rest/services/World_Imagery/MapServer/tile/{z}/{y}/{x}', {maxZoom: 19, attribution: 'Imagery &copy; Esri'});
const sl = L.polygon(strip, {color:'#cc0000', weight:3, fillColor:'#ffff00', fillOpacity:0.28}).addTo(map).bindTooltip('Demarcated strip — __AREA__ ac');
const rl = L.polygon(rest, {color:'#777', weight:2, dashArray:'5,5', fillColor:'#999', fillOpacity:0.12}).addTo(map).bindTooltip('Remainder');
const wl = L.polygon(whole, {color:'#cc0000', weight:2, fill:false}).addTo(map).bindTooltip('Whole parcel');
corners.forEach(c=>L.tooltip({permanent:true, direction:c[3], className:'coord', offset:(c[3]==='left'?[-10,0]:[10,0])}).setLatLng([c[0],c[1]]).setContent(c[2]).addTo(map));
corners.forEach(c=>L.circleMarker([c[0],c[1]], {radius:3,color:'#000',weight:1,fillColor:'#ffdd00',fillOpacity:1}).addTo(map));
L.tooltip({permanent:true, direction:'center', className:'area'}).setLatLng(__STRIP_CENTER__).setContent('__AREA_LABEL__').addTo(map);
verts.forEach((p,i)=>L.circleMarker(p, {radius:4,color:'#0033cc',fillOpacity:1}).addTo(map).bindTooltip('P'+(i+1)+' '+p[0].toFixed(6)+', '+p[1].toFixed(6)));
L.control.layers(null, {'Google satellite':google, 'Esri imagery':esri, 'Demarcated strip':sl, 'Remainder':rl, 'Whole parcel':wl}).addTo(map);
L.control.scale().addTo(map);
</script></body></html>
"#;

fn stats_json(d: &Demarcation, verts: &[Vertex]) -> String {
    let ring = |poly: &[P]| -> String {
        let v: Vec<String> = d
            .ring_ll(poly)
            .iter()
            .map(|(lat, lon)| format!("[{lon:.6},{lat:.6}]"))
            .collect();
        format!("[{}]", v.join(","))
    };
    let (clat, clon) = d.latlon(d.cut.0);
    let (dlat, dlon) = d.latlon(d.cut.1);
    let whole_geo = geodesic_area_acres(&d.ring_ll(&d.whole));
    let strip_geo = geodesic_area_acres(&d.ring_ll(&d.strip));
    format!(
        "{{\n  \"title\": \"FMB parcel\",\n  \"vertices\": {n},\n  \"whole_acres\": {whole:.4},\n  \"strip_acres\": {strip:.4},\n  \"remainder_acres\": {rem:.4},\n  \"whole_acres_geodesic\": {whole_geo:.4},\n  \"strip_acres_geodesic\": {strip_geo:.4},\n  \"from_side\": {side},\n  \"offset_m\": {off:.3},\n  \"cut_length_m\": {cutlen:.3},\n  \"cut_endpoints_latlon\": [[{clat:.6}, {clon:.6}], [{dlat:.6}, {dlon:.6}]],\n  \"affine_residual_m\": {res:.4},\n  \"whole_ring\": {wr},\n  \"strip_ring\": {sr},\n  \"remainder_ring\": {rr}\n}}\n",
        n = verts.len(),
        whole = area(&d.whole) / ACRE_M2,
        strip = area(&d.strip) / ACRE_M2,
        rem = area(&d.remainder) / ACRE_M2,
        whole_geo = whole_geo,
        strip_geo = strip_geo,
        side = d.side,
        off = d.offset_m,
        cutlen = d.cut.0.dist(d.cut.1),
        clat = clat,
        clon = clon,
        dlat = dlat,
        dlon = dlon,
        res = d.residual_m,
        wr = ring(&d.whole),
        sr = ring(&d.strip),
        rr = ring(&d.remainder),
    )
}

fn print_help() {
    println!(
        "land-overlay — FMB parcel strip demarcation + KML/HTML overlays\n\n\
         USAGE:\n  land-overlay --vertices fmb.csv --acres 3.0 --from-side 2 --out PREFIX\n\n\
         ARGS:\n\
         \x20 --vertices PATH   CSV rows `lat,lon,easting,northing` (header optional)\n\
         \x20 --acres F         area of the strip in acres\n\
         \x20 --from-side N     1-based side (vertex N -> N+1) the strip is measured from [default 1]\n\
         \x20 --out PREFIX      output prefix (writes PREFIX.kml, PREFIX.html, PREFIX.json)\n\
         \x20 --title STR       overlay/document title [default \"Parcel overlay\"]\n\
         \x20 --no-html         skip the Leaflet preview\n\
         \x20 --no-kml          skip the KML\n\
         \x20 --help            show this help"
    );
}

fn main() -> Result<()> {
    let mut vertices: Option<PathBuf> = None;
    let mut acres: Option<f64> = None;
    let mut side = 1usize;
    let mut out: Option<PathBuf> = None;
    let mut title = String::from("Parcel overlay");
    let (mut no_html, mut no_kml) = (false, false);

    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--vertices" => {
                vertices = Some(PathBuf::from(args.next().ok_or("--vertices needs a path")?))
            }
            "--acres" => {
                acres = Some(args.next().ok_or("--acres needs a number")?.parse()?);
            }
            "--from-side" => side = args.next().ok_or("--from-side needs N")?.parse()?,
            "--out" => out = Some(PathBuf::from(args.next().ok_or("--out needs a prefix")?)),
            "--title" => title = args.next().ok_or("--title needs text")?,
            "--no-html" => no_html = true,
            "--no-kml" => no_kml = true,
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            other => bail!("unknown argument {other:?} (try --help)"),
        }
    }
    let vertices = vertices.ok_or("missing --vertices (try --help)")?;
    let acres = acres.ok_or("missing --acres (try --help)")?;
    let out = out.ok_or("missing --out prefix (try --help)")?;

    let verts = parse_vertices(&vertices)?;
    let d = demarcate(&verts, acres, side)?;

    let json_path = with_ext(&out, "json");
    let kml_path = with_ext(&out, "kml");
    let html_path = with_ext(&out, "html");
    fs::write(&json_path, stats_json(&d, &verts))?;
    if !no_kml {
        write_kml(&d, &verts, &title, &kml_path)?;
    }
    if !no_html {
        write_html(&d, &verts, &title, &html_path)?;
    }

    println!(
        "whole parcel      : {:.4} ac ({} m²)",
        area(&d.whole) / ACRE_M2,
        thousands(area(&d.whole))
    );
    println!(
        "demarcated strip  : {:.4} ac ({} m²) from side {}",
        area(&d.strip) / ACRE_M2,
        thousands(area(&d.strip)),
        d.side
    );
    println!(
        "  spherical check : {:.4} ac (authalic-R area of the same corners)",
        geodesic_area_acres(&d.ring_ll(&d.strip))
    );
    println!("remainder         : {:.4} ac", area(&d.remainder) / ACRE_M2);
    println!("offset from side  : {:.3} m", d.offset_m);
    let (a, b) = (d.latlon(d.cut.0), d.latlon(d.cut.1));
    println!(
        "cut endpoints     : {:.6},{:.6} -> {:.6},{:.6} ({:.2} m)",
        a.0,
        a.1,
        b.0,
        b.1,
        d.cut.0.dist(d.cut.1)
    );
    println!(
        "affine residual   : {:.3} m (UTM->lat/lon fit on the vertices)",
        d.residual_m
    );
    let html_note = if no_html {
        String::new()
    } else {
        format!(", {}", html_path.display())
    };
    println!(
        "wrote             : {}, {}{}",
        json_path.display(),
        kml_path.display(),
        html_note
    );
    Ok(())
}

fn with_ext(prefix: &std::path::Path, ext: &str) -> PathBuf {
    let mut p = prefix.to_path_buf();
    let name = p
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    p.set_file_name(format!("{name}.{ext}"));
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmb() -> Vec<Vertex> {
        // Synthetic 5-vertex clockwise parcel (~6.37 ac) near 12.00N, 77.00E
        vec![
            Vertex {
                lat: 12.000000,
                lon: 77.001500,
                e: 717922.2,
                n: 1327345.3,
            },
            Vertex {
                lat: 12.000200,
                lon: 77.000000,
                e: 717758.7,
                n: 1327366.2,
            },
            Vertex {
                lat: 12.001400,
                lon: 76.999800,
                e: 717735.9,
                n: 1327498.8,
            },
            Vertex {
                lat: 12.001200,
                lon: 77.001800,
                e: 717953.9,
                n: 1327478.3,
            },
            Vertex {
                lat: 12.000800,
                lon: 77.001750,
                e: 717948.8,
                n: 1327434.0,
            },
        ]
    }

    #[test]
    fn area_and_sides_match_fmb() {
        let v = fmb();
        let poly: Vec<P> = v.iter().map(|p| P::new(p.e, p.n)).collect();
        assert!(
            (area(&poly) / ACRE_M2 - 6.372).abs() < 0.01,
            "area {}",
            area(&poly) / ACRE_M2
        );
        let mut sides = Vec::new();
        for i in 0..v.len() {
            let j = (i + 1) % v.len();
            sides.push(P::new(v[i].e, v[i].n).dist(P::new(v[j].e, v[j].n)));
        }
        for (got, want) in sides.iter().zip([164.83, 134.55, 218.96, 44.59, 92.60]) {
            assert!((got - want).abs() < 0.05, "side {got} vs {want}");
        }
    }

    #[test]
    fn western_three_acres() {
        let d = demarcate(&fmb(), 3.0, 2).unwrap();
        assert!(
            (area(&d.strip) / ACRE_M2 - 3.0).abs() < 1e-6,
            "{:?}",
            area(&d.strip) / ACRE_M2
        );
        assert!(
            d.offset_m > 50.0 && d.offset_m < 150.0,
            "offset {}",
            d.offset_m
        );
        assert!((area(&d.remainder) / ACRE_M2 - 3.372).abs() < 0.01);
        assert!(d.residual_m < 0.2, "affine residual {}", d.residual_m);
        let geo = geodesic_area_acres(&d.ring_ll(&d.strip));
        assert!((geo - 3.0).abs() < 0.02, "geodesic {geo}");
    }

    #[test]
    fn rejects_oversized_request() {
        assert!(demarcate(&fmb(), 7.0, 2).is_err());
    }

    #[test]
    fn reversed_vertex_order_same_strip() {
        let d1 = demarcate(&fmb(), 3.0, 2).unwrap();
        let mut rev = fmb();
        rev.reverse();
        let d2 = demarcate(&rev, 3.0, 3).unwrap();
        assert!((area(&d2.strip) / ACRE_M2 - 3.0).abs() < 1e-6);
        assert!((d2.offset_m - d1.offset_m).abs() < 1e-9);
        let (a1, b1) = (d1.latlon(d1.cut.0), d1.latlon(d1.cut.1));
        let (a2, b2) = (d2.latlon(d2.cut.0), d2.latlon(d2.cut.1));
        let near =
            |p: (f64, f64), q: (f64, f64)| (p.0 - q.0).abs() < 1e-6 && (p.1 - q.1).abs() < 1e-6;
        assert!((near(a1, a2) && near(b1, b2)) || (near(a1, b2) && near(b1, a2)));
    }

    #[test]
    fn kml_and_html_contain_rings() {
        let v = fmb();
        let d = demarcate(&v, 3.0, 2).unwrap();
        let dir = std::env::temp_dir();
        let kml = dir.join("land_overlay_test.kml");
        let html = dir.join("land_overlay_test.html");
        write_kml(&d, &v, "Test", &kml).unwrap();
        write_html(&d, &v, "Test", &html).unwrap();
        let k = fs::read_to_string(&kml).unwrap();
        let h = fs::read_to_string(&html).unwrap();
        assert!(k.contains("<kml xmlns"));
        assert!(k.contains("76.999800,12.001400"));
        assert!(h.contains("const strip = [["));
        assert!(h.contains("[12.001400,76.999800]"));
        let _ = fs::remove_file(kml);
        let _ = fs::remove_file(html);
    }
}
