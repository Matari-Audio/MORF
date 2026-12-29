// Up to four traces in one quad. The data grid holds nine rows for each trace, folded where they are
// wider than the grid: low, high, the least and the greatest of both near a column, effective value, tint, crowding.
struct Params {
    grid: vec4<f32>,   // width, height, folds, columns
    map: vec4<f32>,    // columns across, columns from the left edge to column 0, gain, share of the half height
    body: vec4<f32>,   // fill to the centre, fill between low and high, core, how far the fill fades to the centre
    light: vec4<f32>,  // glow inside, glow outside, beam, width of a bar in columns (0: no bars)
    mode: vec4<f32>,   // traces, 1: the first two are before and after, tint, reach of the glow
    half: vec4<f32>,   // half the line width of each trace
    ink0: vec4<f32>,
    ink1: vec4<f32>,
    ink2: vec4<f32>,
    ink3: vec4<f32>,
    fills: vec4<f32>,  // how much of `body` each trace has
    added: vec4<f32>,
    cut: vec4<f32>,
    kept: vec4<f32>,
    place: vec4<f32>,  // 1: the shapes stand on the floor; columns from sample to sample (0: no stems), the first one, width of a stem
    turn: vec4<f32>,   // 1: time runs from the floor up, 1: fills are `added` above the centre and cut below it, 1: Body shape, 0..=1: live trace emissive core lift
}

fn cell(i: f32, row: f32, g: vec4<f32>) -> f32 {
    let at = clamp(i, 0.0, g.w - 1.0);
    if g.z < 1.5 {
        return sample_data(vec2<f32>((at + 0.5) / g.x, (row + 0.5) / g.y));
    }
    let fold = floor(at / g.x);
    return sample_data(vec2<f32>((at - fold * g.x + 0.5) / g.x, (row * g.z + fold + 0.5) / g.y));
}

// How far `q` is from the line between two ends.
fn reach(q: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let d = b - a;
    let t = clamp(dot(q - a, d) / max(dot(d, d), 0.000001), 0.0, 1.0);
    return length(q - a - d * t);
}

// How far `q` (px from the centre of column `i`, up) is from the line through a row's columns, at most
// `limit`. It looks outwards from `q`, and stops where no line can be nearer than the one it has.
fn near(q: vec2<f32>, i: f32, row: f32, pitch: f32, amp: f32, limit: f32, g: vec4<f32>) -> f32 {
    var best = limit;
    var left = cell(i, row, g);
    var right = left;
    let max_steps = min(25.0, ceil(limit / max(pitch, 0.0001)) + 1.0);
    for (var j = 0; j < 25; j++) {
        let x = f32(j);
        if x >= max_steps || x * pitch - q.x > best { break; }
        let after = cell(i + x + 1.0, row, g);
        if abs(right) < 8.0 && abs(after) < 8.0 {
            best = min(best, reach(q, vec2<f32>(x * pitch, right * amp), vec2<f32>((x + 1.0) * pitch, after * amp)));
        }
        right = after;
        let before = cell(i - x - 1.0, row, g);
        if abs(left) < 8.0 && abs(before) < 8.0 {
            best = min(best, reach(q, vec2<f32>(-(x + 1.0) * pitch, before * amp), vec2<f32>(-x * pitch, left * amp)));
        }
        left = before;
    }
    return best;
}

// How much longer an edge is than the px it spans, without a step from one column to the next.
fn lean(i: f32, part: f32, row: f32, a: f32, b: f32, steep: f32, g: vec4<f32>) -> f32 {
    let before = cell(i - 1.0, row, g);
    let after = cell(i + 2.0, row, g);
    let d = mix(b - select(a, before, abs(before) < 8.0), select(b, after, abs(after) < 8.0) - a, part) * 0.5 * steep;
    return sqrt(1.0 + d * d);
}

fn over(top: vec4<f32>, under: vec4<f32>) -> vec4<f32> {
    return top + under * (1.0 - top.w);
}

fn paint(c: vec4<f32>, a: f32) -> vec4<f32> {
    return vec4<f32>(c.rgb, 1.0) * (c.w * clamp(a, 0.0, 1.0));
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    let g = p.grid;
    var size = in.size;
    var local = in.local;
    if p.turn.x > 0.5 {
        size = vec2<f32>(in.size.y, in.size.x);
        local = vec2<f32>(in.size.y - in.local.y, in.size.x - in.local.x);
    }
    let pitch = size.x / p.map.x;
    let reach_px = min(p.mode.w * in.scale, 22.0 * pitch);
    let floor_up = p.place.x > 0.5;
    let amp = size.y * p.map.w * p.map.z * select(0.5, 1.0, floor_up);
    let y = size.y * select(0.5, 0.5 + 0.5 * p.map.w, floor_up) - local.y;
    let place = local.x / pitch - p.map.y - 0.5;
    var out = vec4<f32>(0.0);
    var before = 0.0;
    var before_line = vec4<f32>(0.0);
    for (var n = 0; n < 4; n++) {
        let trace = f32(n);
        if trace >= p.mode.x { break; }
        var ink = p.ink0;
        var hw = p.half.x;
        var fill = p.fills.x;
        if n == 1 { ink = p.ink1; hw = p.half.y; fill = p.fills.y; }
        if n == 2 { ink = p.ink2; hw = p.half.z; fill = p.fills.z; }
        if n == 3 { ink = p.ink3; hw = p.half.w; fill = p.fills.w; }
        hw = hw * in.scale;
        let row = trace * 9.0;
        let bars = p.light.w > 0.0;
        let stems = p.place.y > 0.0;
        let solid = bars || stems;
        // A stem is where its sample is, and that need not be the centre of a column.
        let stem = p.place.z + floor((place - p.place.z) / max(p.place.y, 0.001) + 0.5) * p.place.y;
        let i = select(floor(place), floor(select(place + 0.5, stem, stems)), solid);
        let part = select(place - i, select(0.0, stem - i, stems), solid);
        // Most of a picture is empty: two reads tell whether anything of this trace is near.
        let lo_least = cell(i, row + 2.0, g) * amp;
        let hi_most = cell(i, row + 5.0, g) * amp;
        let light_px = select(0.0, reach_px, p.light.x + p.light.y > 0.0);
        let margin = max(max(light_px, p.light.w * pitch), p.place.w * in.scale) + hw + 1.5;
        var h0 = -9.0;
        var h1 = -9.0;
        var l0 = 9.0;
        var l1 = 9.0;
        if y > min(lo_least, 0.0) - margin && y < max(hi_most, 0.0) + margin {
            l0 = cell(i, row, g);
            h0 = cell(i, row + 1.0, g);
            l1 = cell(i + 1.0, row, g);
            h1 = cell(i + 1.0, row + 1.0, g);
        }
        var lobe = 0.0;
        var band = 0.0;
        var core = 0.0;
        var line = 0.0;
        var hot_core = 0.0;
        var busy = 0.0;
        var glow = 0.0;
        var depth = 1.0;
        var beam = 1.0;
        var sh = 1.0;
        if h0 > -8.0 && (h1 > -8.0 || solid) {
            let hi = mix(h0, select(h0, h1, h1 > -8.0), part) * amp;
            let lo = mix(l0, select(l0, l1, h1 > -8.0), part) * amp;
            let top = max(hi, 0.0);
            let bottom = min(lo, 0.0);
            if stems {
                // From the centre to the sample, with a dot on it.
                let w = p.place.w * in.scale * 0.5;
                let x = abs(place - stem) * pitch;
                let tip = select(lo, hi, hi > -lo);
                let along = max(max(min(tip, 0.0) - y, y - max(tip, 0.0)), 0.0);
                let dot = length(vec2<f32>(x, y - tip)) - 2.0 * w;
                lobe = clamp(0.5 - min(length(vec2<f32>(x, along)) - w, dot), 0.0, 1.0);
            } else if bars {
                // A rounded bar, never thinner than a dot.
                let w = p.light.w * pitch * 0.5;
                let h = max((top - bottom) * 0.5, w);
                let c = vec2<f32>(abs(place - i) * pitch, abs(y - (top + bottom) * 0.5));
                let k = max(c - vec2<f32>(0.0, h - w), vec2<f32>(0.0));
                lobe = clamp(w + 0.5 - length(k), 0.0, 1.0);
            } else {
                // An edge matters only near it. Everywhere else a pixel is inside or outside.
                let room = hw + 1.5;
                let lo_most = cell(i, row + 3.0, g) * amp;
                let hi_least = cell(i, row + 4.0, g) * amp;
                let at_hi = y > hi_least - room && y < hi_most + room;
                let at_lo = y > lo_least - room && y < lo_most + room;
                if at_hi || at_lo || abs(y) < room {
                    if at_hi { sh = lean(i, part, row + 1.0, h0, h1, amp / pitch, g); }
                    var sl = 1.0;
                    if at_lo { sl = lean(i, part, row, l0, l1, amp / pitch, g); }
                    let above = select(top - y, (hi - y) / sh, hi > 0.0);
                    let below = select(y - bottom, (y - lo) / sl, lo < 0.0);
                    // A steep edge is soft along its slope, but no picture is higher than its peak.
                    let highest = max(mix(hi_most, cell(i + 1.0, row + 5.0, g) * amp, part), 0.0);
                    let lowest = min(mix(lo_least, cell(i + 1.0, row + 2.0, g) * amp, part), 0.0);
                    let within = clamp(highest + 1.0 - y, 0.0, 1.0) * clamp(y + 1.0 - lowest, 0.0, 1.0);
                    lobe = within * clamp(above + 0.5, 0.0, 1.0) * clamp(below + 0.5, 0.0, 1.0) * clamp(top - bottom, 0.0, 1.0);
                    let inside = min((hi - y) / sh, (y - lo) / sl);
                    band = within * clamp(inside + 0.5, 0.0, 1.0) * clamp(hi - lo, 0.0, 1.0);
                } else {
                    lobe = select(0.0, 1.0, y < top && y > bottom);
                    band = select(0.0, 1.0, y < hi && y > lo);
                }
                var rms = 0.0;
                if lobe > 0.0 && p.body.z + p.light.z > 0.0 {
                    rms = mix(cell(i, row + 6.0, g), cell(i + 1.0, row + 6.0, g), part) * amp;
                }
                core = lobe * clamp(rms + 0.5 - abs(y), 0.0, 1.0) * clamp(rms, 0.0, 1.0);
                let u = (y - (hi + lo) * 0.5) / max(max(rms, (hi - lo) * 0.35), 1.0);
                beam = mix(1.0, 0.2 + 0.8 * exp(-1.5 * u * u), p.light.z);

                let q = vec2<f32>(part * pitch, y);
                // Both ends of a wave that is only a line are the same.
                let twin = abs(hi_most - lo_most) + abs(hi_least - lo_least) < 0.01;
                // The deep inside of a wide shape has neither line nor light, so it needs no search.
                let limit = hw + max(light_px, 1.0);
                var d = limit;
                let need_glow = light_px > 0.0 && !(p.mode.y > 0.5 && n == 0);
                if (hw > 0.0 || need_glow) && ink.w > 0.0 {
                    if y > hi_least - limit && y < hi_most + limit {
                        d = near(q, i, row + 1.0, pitch, amp, d, g);
                    }
                    if !twin && y > lo_least - limit && y < lo_most + limit {
                        d = near(q, i, row, pitch, amp, d, g);
                    }
                }
                line = min(clamp(hw + 0.5 - d, 0.0, 1.0), hw * 2.0);
                let is_live = trace >= p.mode.x - 1.5;
                if is_live && p.turn.w > 0.0 && hw > 0.0 {
                    let core_hw = max(hw * 0.55, 0.45);
                    hot_core = clamp(core_hw + 0.35 - d, 0.0, 1.0) * p.turn.w;
                }
                if d < limit {
                    busy = mix(cell(i, row + 8.0, g), cell(i + 1.0, row + 8.0, g), part);
                    let r = clamp((d - hw) / max(light_px, 1.0), 0.0, 1.0);
                    glow = pow(1.0 - r, 3.0) * mix(p.light.y * (1.0 - 0.8 * busy), p.light.x, max(lobe, band));
                }
                // Where waves crowd together the lines would hide the picture.
                line = line * (1.0 - 0.65 * busy);
                // A beam that moves fast leaves less light.
                line = line * mix(1.0, 1.0 / sqrt(1.0 + (sh - 1.0) * 0.3), p.light.z);
            }
            let edge = max(select(-bottom, top, y > 0.0), 1.0);
            depth = mix(1.0, 0.25 + 0.75 * clamp(abs(y) / edge, 0.0, 1.0), p.body.w);
        }
        var kept = p.kept;
        if p.mode.z > 0.5 {
            let shade = cell(i + step(0.5, part), row + 7.0, g);
            if shade >= 0.0 {
                let picked = sample_ramp(shade);
                ink = vec4<f32>(picked.rgb, ink.w * picked.w);
                kept = vec4<f32>(picked.rgb, p.kept.w * picked.w);
            }
        }
        if p.mode.y > 0.5 && n == 0 {
            before = lobe;
            before_line = paint(ink, line);
        } else {
            if p.mode.y > 0.5 && n == 1 {
                out = over(paint(p.cut, max(before - lobe, 0.0)), out);
                out = over(paint(p.added, max(lobe - before, 0.0)), out);
                out = over(paint(kept, min(before, lobe) * p.body.x * depth * fill), out);
                out = over(before_line, out);
            } else {
                var body = ink;
                if p.turn.y > 0.5 && fill > 0.0 {
                    // The line turns into the colour of its side on the way out.
                    body = select(p.cut, p.added, y > 0.0);
                    ink = mix(ink, vec4<f32>(body.rgb, ink.w), clamp(abs(y) / (size.y * 0.5), 0.0, 1.0));
                }
                out = over(paint(body, lobe * p.body.x * depth * fill), out);
            }
            let inner = select(ink, kept, p.mode.y > 0.5 && n == 1);
            // In before_after Body mode, `band` equals `lobe` everywhere and would wash out `added`
            // and `before_line`, whereas single-trace Body (e.g. Look::PHOSPHOR) keeps `band`.
            let band_alpha = select(band * p.body.y * beam * fill, 0.0, p.mode.y > 0.5 && n == 1 && p.turn.z > 0.5);
            out = over(paint(inner, band_alpha), out);
            out = over(paint(inner, core * p.body.z * fill), out);
            out = over(paint(ink, glow), out);
            out = over(paint(ink, line), out);
            if hot_core > 0.0 {
                let hot_col = vec4<f32>(mix(ink.rgb, vec3<f32>(1.0, 1.0, 1.0), 0.68), ink.w);
                out = over(paint(hot_col, hot_core * line), out);
            }
        }
    }
    return out;
}
