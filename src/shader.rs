use crate::unity_version::UnityVersion;
use crate::value::UnityValue;
use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt::Write;
use std::sync::OnceLock;

pub type Disassembler = fn(&[u8]) -> Option<String>;

static DX_DISASSEMBLER: OnceLock<Disassembler> = OnceLock::new();

pub fn set_dx_disassembler(f: Disassembler) {
    let _ = DX_DISASSEMBLER.set(f);
}

const NONINIT: &str = "<noninit>";

const HEADER: &str = "// Reconstructed from compiled shader data: not a valid shader file\n";

pub fn shader_name(value: &UnityValue) -> Option<String> {
    let parsed = value.get("m_ParsedForm").and_then(|p| p.get("m_Name")).and_then(UnityValue::as_str);
    parsed.or_else(|| value.get("m_Name").and_then(UnityValue::as_str)).filter(|s| !s.is_empty()).map(str::to_string)
}

pub fn platform_names(value: &UnityValue) -> Vec<&'static str> {
    arr(value.get("platforms")).iter().map(|p| platform_name(num(Some(p)))).collect()
}

pub fn shader_text(value: &UnityValue, version: &UnityVersion) -> Option<String> {
    let script = bytes(value.get("m_Script")).filter(|b| !b.is_empty()).map(|b| String::from_utf8_lossy(&b).into_owned());
    if let Some(blob) = bytes(value.get("m_SubProgramBlob")).filter(|b| !b.is_empty()) {
        let size = usize::try_from(num(value.get("decompressedSize"))).ok()?;
        let data = decompress(&blob, size)?;
        let programs = Programs::read(vec![data], version);
        let text = script.unwrap_or_default();
        return Some(format!("{}{}", HEADER, replace_program_indices(&text, &programs)));
    }
    if let Some(parsed) = value.get("m_ParsedForm").filter(|_| value.get("compressedBlob").is_some()) {
        let platforms: Vec<i64> = arr(value.get("platforms")).iter().map(|p| num(Some(p))).collect();
        let blob = bytes(value.get("compressedBlob")).unwrap_or_default();
        let [offsets, compressed, decompressed] = ["offsets", "compressedLengths", "decompressedLengths"].map(|key| nested(value.get(key)));
        let programs: Vec<Option<Programs>> = (0..platforms.len())
            .map(|i| Some(Programs::read(platform_segments(&blob, offsets.get(i).map_or(&[], Vec::as_slice), compressed.get(i).map_or(&[], Vec::as_slice), decompressed.get(i).map_or(&[], Vec::as_slice))?, version)))
            .collect();
        let mut out = String::from(HEADER);
        let ctx = Context { platforms: &platforms, programs: &programs, keywords: strings(parsed.get("m_KeywordNames")) };
        ctx.shader(parsed, &mut out);
        return Some(out);
    }
    script
}

const GL_PLATFORMS: [i64; 4] = [0, 5, 9, 15];
const DOUBLED_SRGB: &[u8] = b"vec3(2.0, 2.0, 2.0) + vec3(0.0549999997";
const DISCARD_SCAN_LIMIT: usize = 64 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Discards {
    pub any: bool,
    pub all: bool,
    pub doubles: bool,
}

#[derive(Default)]
struct FragmentCount {
    total: usize,
    discarding: usize,
    doubling: usize,
}

impl FragmentCount {
    fn add(&mut self, data: &[u8]) {
        let positions = |word: &'static [u8]| data.windows(word.len()).enumerate().filter(move |(_, w)| *w == word).map(|(at, _)| at);
        let starts: Vec<usize> = positions(b"#ifdef FRAGMENT").collect();
        if self.doubling == self.total {
            let doubled: Vec<usize> = positions(DOUBLED_SRGB).collect();
            let ends = starts.iter().skip(1).copied().chain([data.len()]);
            self.doubling += starts.iter().zip(ends).filter(|&(&start, end)| doubled.iter().any(|at| (start..end).contains(at))).count();
        }
        let found: Vec<usize> = positions(b"discard").collect();
        if starts.is_empty() {
            self.total += found.len().min(1);
            self.discarding += found.len().min(1);
        }
        for (i, &start) in starts.iter().enumerate() {
            let end = starts.get(i + 1).copied().unwrap_or(data.len());
            self.total += 1;
            self.discarding += usize::from(found.iter().any(|at| (start..end).contains(at)));
        }
    }

    fn is_settled(&self) -> bool {
        self.discarding > 0 && self.discarding < self.total && self.doubling < self.total
    }

    fn result(&self, is_complete: bool) -> Discards {
        Discards { any: self.discarding > 0, all: is_complete && self.discarding > 0 && self.discarding == self.total, doubles: is_complete && self.doubling > 0 && self.doubling == self.total }
    }
}

pub fn source_discards(value: &UnityValue) -> Discards {
    let mut count = FragmentCount::default();
    if let Some(blob) = bytes(value.get("m_SubProgramBlob")).filter(|b| !b.is_empty()) {
        let size = num(value.get("decompressedSize")) as usize;
        if size <= DISCARD_SCAN_LIMIT && let Some(data) = decompress(&blob, size) {
            count.add(&data);
        }
        return count.result(true);
    }
    let blob = bytes(value.get("compressedBlob")).unwrap_or_default();
    let [offsets, compressed, decompressed] = ["offsets", "compressedLengths", "decompressedLengths"].map(|key| nested(value.get(key)));
    let mut budget = DISCARD_SCAN_LIMIT;
    for (i, _) in arr(value.get("platforms")).iter().enumerate().filter(|(_, p)| GL_PLATFORMS.contains(&num(Some(p)))) {
        let (Some(starts), Some(lens), Some(sizes)) = (offsets.get(i), compressed.get(i), decompressed.get(i)) else { continue };
        for ((&start, &len), &size) in starts.iter().zip(lens).zip(sizes) {
            let (start, size) = (start as usize, size as usize);
            let Some(left) = budget.checked_sub(size) else { return count.result(false) };
            budget = left;
            let data = start.checked_add(len as usize).and_then(|end| blob.get(start..end)).and_then(|data| decompress(data, size));
            if let Some(data) = data {
                count.add(&data);
            }
            if count.is_settled() {
                return count.result(true);
            }
        }
    }
    count.result(true)
}

fn platform_segments(blob: &[u8], offsets: &[u64], compressed: &[u64], decompressed: &[u64]) -> Option<Vec<Vec<u8>>> {
    let segment = |(j, &start): (usize, &u64)| {
        let start = start as usize;
        let end = start.checked_add(*compressed.get(j)? as usize)?;
        decompress(blob.get(start..end)?, *decompressed.get(j)? as usize)
    };
    offsets.iter().enumerate().map(segment).collect()
}

fn is_flat_value(text: &str) -> bool {
    let is_uniform = text.strip_prefix('_').and_then(|rest| rest.split_once('.')).is_some_and(|(name, part)| part.len() == 1 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    is_uniform || text.parse::<f32>().is_ok()
}

fn writes_flat_alpha(source: &str) -> bool {
    let Some((_, fragment)) = source.split_once("#ifdef FRAGMENT") else { return false };
    let written = |line: &str| {
        let (target, value) = line.trim().strip_suffix(';')?.split_once(" = ")?;
        let part = target.to_ascii_lowercase().strip_prefix("sv_target0")?.to_string();
        (part.is_empty() || part.starts_with('.') && part.contains('w')).then(|| part == ".w" && is_flat_value(value))
    };
    let writes: Vec<bool> = fragment.lines().filter_map(written).collect();
    !fragment.contains("discard") && !writes.is_empty() && writes.iter().all(|&flat| flat)
}

pub fn has_flat_alpha(value: &UnityValue) -> bool {
    const DRAWS_VISIBLE: [f32; 2] = [3.0, 4.0];
    let first_sub = value.get("m_ParsedForm").and_then(|parsed| arr(parsed.get("m_SubShaders")).first());
    let passes = arr(first_sub.and_then(|sub| sub.get("m_Passes")));
    let draws = |pass: &&UnityValue| {
        let state = pass.get("m_State");
        let mask = state.and_then(|s| s.get("rtBlend0")).and_then(|blend| blend.get("colMask"));
        num(pass.get("m_Type")) == 0 && value_of(mask).0 != 0.0 && DRAWS_VISIBLE.contains(&value_of(state.and_then(|s| s.get("zTest"))).0)
    };
    let Some(stage) = passes.iter().find(draws).and_then(|pass| pass.get("progVertex")) else { return false };
    let players = arr(stage.get("m_PlayerSubPrograms")).iter().flat_map(|group| arr(Some(group)));
    let subs: Vec<(i64, usize)> = arr(stage.get("m_SubPrograms")).iter().chain(players).map(|sub| (num(sub.get("m_GpuProgramType")), num(sub.get("m_BlobIndex")) as usize)).collect();
    let blob = bytes(value.get("compressedBlob")).unwrap_or_default();
    let [offsets, compressed, decompressed] = ["offsets", "compressedLengths", "decompressedLengths"].map(|key| nested(value.get(key)));
    let mut is_found = false;
    for (i, platform) in arr(value.get("platforms")).iter().map(|p| num(Some(p))).enumerate().filter(|(_, p)| GL_PLATFORMS.contains(p)) {
        let indices: HashSet<usize> = subs.iter().filter(|(kind, _)| usable(platform, *kind)).map(|(_, index)| *index).collect();
        let (Some(starts), Some(lens), Some(sizes)) = (offsets.get(i), compressed.get(i), decompressed.get(i)) else { continue };
        if indices.is_empty() {
            continue;
        }
        if sizes.iter().sum::<u64>() > DISCARD_SCAN_LIMIT as u64 {
            return false;
        }
        let Some(segments) = platform_segments(&blob, starts, lens, sizes) else { return false };
        let programs = Programs::read(segments, &UnityVersion::default());
        if !indices.iter().all(|&index| programs.get(index).is_some_and(|p| writes_flat_alpha(&String::from_utf8_lossy(&p.code)))) {
            return false;
        }
        is_found = true;
    }
    is_found
}

fn decompress(data: &[u8], size: usize) -> Option<Vec<u8>> {
    if size > 256 * 1024 * 1024 || crate::pressure::allow(size as u64).is_err() {
        return None;
    }
    if data.len() == size {
        return Some(data.to_vec());
    }
    let mut out = Vec::new();
    out.try_reserve_exact(size).ok()?;
    out.resize(size, 0);
    let n = lz4_flex::block::decompress_into(data, &mut out).ok()?;
    out.truncate(n);
    Some(out)
}

fn bytes(v: Option<&UnityValue>) -> Option<Cow<'_, [u8]>> {
    match v? {
        UnityValue::Bytes(b) => Some(Cow::Borrowed(b)),
        UnityValue::String(s) => Some(Cow::Borrowed(s.as_bytes())),
        UnityValue::Array(a) => Some(Cow::Owned(a.iter().map(|x| num(Some(x)) as u8).collect())),
        _ => None,
    }
}

fn arr(v: Option<&UnityValue>) -> &[UnityValue] {
    match v {
        Some(UnityValue::Array(a)) => a,
        _ => &[],
    }
}

fn num(v: Option<&UnityValue>) -> i64 {
    match v {
        Some(UnityValue::Float(f)) => *f as i64,
        Some(UnityValue::Double(f)) => *f as i64,
        Some(UnityValue::Boolean(b)) => *b as i64,
        Some(x) => x.as_i64().unwrap_or(0),
        None => 0,
    }
}

fn float(v: Option<&UnityValue>) -> f32 {
    match v {
        Some(UnityValue::Float(f)) => *f,
        Some(UnityValue::Double(f)) => *f as f32,
        other => num(other) as f32,
    }
}

fn text(v: Option<&UnityValue>) -> &str {
    v.and_then(UnityValue::as_str).unwrap_or("")
}

fn strings(v: Option<&UnityValue>) -> Vec<String> {
    arr(v).iter().filter_map(|s| s.as_str().map(str::to_string)).collect()
}

fn nested(v: Option<&UnityValue>) -> Vec<Vec<u64>> {
    arr(v)
        .iter()
        .map(|x| match x {
            UnityValue::Array(inner) => inner.iter().map(|y| num(Some(y)) as u64).collect(),
            other => vec![num(Some(other)) as u64],
        })
        .collect()
}

fn fmt_f(f: f32) -> String {
    let s = format!("{}", f);
    if s == "-0" { "0".to_string() } else { s }
}

struct SubProgram {
    kind: i32,
    keywords: Vec<String>,
    local_keywords: Vec<String>,
    code: Vec<u8>,
}

struct Programs {
    segments: Vec<Vec<u8>>,
    entries: Vec<(usize, usize, usize)>,
}

impl Programs {
    fn read(segments: Vec<Vec<u8>>, version: &UnityVersion) -> Self {
        let mut entries = Vec::new();
        if let Some(first) = segments.first() {
            let n = le_u32(first, 0).unwrap_or(0) as usize;
            let wide = if version.is_empty() { segments.len() > 1 || 4 + n * 12 <= first.len() } else { *version >= (2019, 3) };
            let stride = if wide { 12 } else { 8 };
            for i in 0..n {
                let at = 4 + i * stride;
                let (Some(offset), Some(len)) = (le_u32(first, at), le_u32(first, at + 4)) else { break };
                let segment = if wide { le_u32(first, at + 8).unwrap_or(0) } else { 0 };
                entries.push((offset as usize, len as usize, segment as usize));
            }
        }
        Self { segments, entries }
    }

    fn get(&self, index: usize) -> Option<SubProgram> {
        let (offset, len, segment) = *self.entries.get(index)?;
        let data = self.segments.get(segment)?;
        let end = offset.checked_add(len)?.min(data.len());
        let mut r = BlobReader { data: &data[..end], pos: offset };
        let version = r.i32()?;
        let kind = r.i32()?;
        r.pos += 12;
        if version >= 201608170 {
            r.pos += 4;
        }
        let keywords = r.strings()?;
        let local_keywords = if (201806140..202012090).contains(&version) { r.strings()? } else { Vec::new() };
        let size = r.i32()? as usize;
        let code = r.data.get(r.pos..r.pos.checked_add(size)?)?.to_vec();
        Some(SubProgram { kind, keywords, local_keywords, code })
    }
}

fn le_u32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

struct BlobReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl BlobReader<'_> {
    fn i32(&mut self) -> Option<i32> {
        let v = le_u32(self.data, self.pos)? as i32;
        self.pos += 4;
        Some(v)
    }

    fn strings(&mut self) -> Option<Vec<String>> {
        let n = self.i32()?;
        if n < 0 || n as usize > self.data.len() / 4 {
            return None;
        }
        (0..n)
            .map(|_| {
                let len = self.i32()? as usize;
                let s = String::from_utf8_lossy(self.data.get(self.pos..self.pos.checked_add(len)?)?).into_owned();
                self.pos = (self.pos + len + 3) & !3;
                Some(s)
            })
            .collect()
    }
}

fn replace_program_indices(script: &str, programs: &Programs) -> String {
    let mut out = String::with_capacity(script.len());
    for line in script.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let index = trimmed.strip_prefix("GpuProgramIndex ").and_then(|rest| rest.trim().parse::<usize>().ok());
        match index.and_then(|i| programs.get(i)) {
            Some(p) => {
                out.push_str(&export_program(&p, &[]));
                out.push('\n');
            }
            None => out.push_str(line),
        }
    }
    out
}

fn platform_name(p: i64) -> &'static str {
    match p {
        0 => "openGL",
        1 => "d3d9",
        2 => "xbox360",
        3 => "ps3",
        4 => "d3d11",
        5 => "gles",
        6 => "glesdesktop",
        7 => "flash",
        8 => "d3d11_9x",
        9 => "gles3",
        10 => "psp2",
        11 => "ps4",
        12 => "xboxone",
        13 => "psm",
        14 => "metal",
        15 => "glcore",
        16 => "n3ds",
        17 => "wiiu",
        18 => "vulkan",
        19 => "switch",
        20 => "xboxone_d3d12",
        21 => "xboxone",
        22 => "xbox_scarlett",
        23 => "ps5",
        24 => "ps5_nggc",
        _ => "unknown",
    }
}

fn usable(platform: i64, kind: i64) -> bool {
    match platform {
        0 => kind == 1,
        1 => (9..=12).contains(&kind),
        2 | 3 | 10 | 11 | 12 | 16 | 17 | 19 | 20 | 21 | 22 | 23 => (26..=30).contains(&kind),
        24 => kind == 32,
        4 => (15..=22).contains(&kind),
        5 => kind == 5,
        8 => kind == 13 || kind == 14,
        9 => (2..=4).contains(&kind),
        14 => kind == 23 || kind == 24,
        15 => (6..=8).contains(&kind),
        18 => kind == 25,
        _ => false,
    }
}

fn export_program(p: &SubProgram, fallback_keywords: &[String]) -> String {
    let mut out = String::new();
    let keywords = if p.keywords.is_empty() { fallback_keywords } else { &p.keywords };
    if !keywords.is_empty() {
        let _ = writeln!(out, "Keywords {{ {}}}", keywords.iter().map(|k| format!("\"{}\" ", k)).collect::<String>());
    }
    if !p.local_keywords.is_empty() {
        let _ = writeln!(out, "Local Keywords {{ {}}}", p.local_keywords.iter().map(|k| format!("\"{}\" ", k)).collect::<String>());
    }
    out.push('"');
    if !p.code.is_empty() {
        out.push_str(&program_code(p.kind, &p.code));
    }
    out.push('"');
    out
}

fn program_code(kind: i32, code: &[u8]) -> String {
    match kind {
        1..=8 => String::from_utf8_lossy(code).into_owned(),
        9..=12 => disassemble(code, "DX9"),
        13..=22 => {
            let start = match code[0] {
                1 => 6,
                2 => 38,
                _ => 1,
            };
            disassemble(code.get(start..).unwrap_or(&[]), "DXBC")
        }
        23 | 24 => metal_source(code),
        25 => format!("// SPIR-V program, {} bytes (not disassembled)\n", code.len()),
        26..=30 => format!("// console program, {} bytes (not disassembled)\n", code.len()),
        _ => format!("// program type {}, {} bytes (not disassembled)\n", kind, code.len()),
    }
}

fn disassemble(code: &[u8], label: &str) -> String {
    match DX_DISASSEMBLER.get().and_then(|f| f(code)) {
        Some(text) => text.replace("\r\n", "\n"),
        None => format!("// {} program, {} bytes (no disassembler available)\n", label, code.len()),
    }
}

fn metal_source(code: &[u8]) -> String {
    let mut pos = 0;
    if le_u32(code, 0) == Some(0xf00dcafe) {
        pos = le_u32(code, 4).map_or(code.len(), |o| o as usize).min(code.len());
        pos = code[pos..].iter().position(|&b| b == 0).map_or(code.len(), |n| pos + n + 1);
    }
    String::from_utf8_lossy(&code[pos..]).into_owned()
}

struct Context<'a> {
    platforms: &'a [i64],
    programs: &'a [Option<Programs>],
    keywords: Vec<String>,
}

impl Context<'_> {
    fn shader(&self, parsed: &UnityValue, out: &mut String) {
        let _ = writeln!(out, "Shader \"{}\" {{", text(parsed.get("m_Name")));
        properties(parsed.get("m_PropInfo"), out);
        for sub in arr(parsed.get("m_SubShaders")) {
            out.push_str("SubShader {\n");
            let lod = num(sub.get("m_LOD"));
            if lod != 0 {
                let _ = writeln!(out, " LOD {}", lod);
            }
            tags(sub.get("m_Tags"), 1, out);
            for pass in arr(sub.get("m_Passes")) {
                self.pass(pass, out);
            }
            out.push_str("}\n");
        }
        let fallback = text(parsed.get("m_FallbackName"));
        if !fallback.is_empty() {
            let _ = writeln!(out, "Fallback \"{}\"", fallback);
        }
        let editor = text(parsed.get("m_CustomEditorName"));
        if !editor.is_empty() {
            let _ = writeln!(out, "CustomEditor \"{}\"", editor);
        }
        for e in arr(parsed.get("m_CustomEditorForRenderPipelines")) {
            let _ = writeln!(out, "CustomEditorForRenderPipeline \"{}\" \"{}\"", text(e.get("customEditorName")), text(e.get("renderPipelineType")));
        }
        out.push_str("}\n");
    }

    fn pass(&self, pass: &UnityValue, out: &mut String) {
        match num(pass.get("m_Type")) {
            1 => {
                let _ = writeln!(out, " UsePass \"{}\"", text(pass.get("m_UseName")));
                return;
            }
            2 => {
                out.push_str(" GrabPass {\n");
                let name = text(pass.get("m_TextureName"));
                if !name.is_empty() {
                    let _ = writeln!(out, "  \"{}\"", name);
                }
                out.push_str(" }\n");
                return;
            }
            _ => out.push_str(" Pass {\n"),
        }
        if let Some(state) = pass.get("m_State") {
            shader_state(state, out);
        }
        tags(pass.get("m_Tags"), 2, out);
        for (field, label) in [("progVertex", "vp"), ("progFragment", "fp"), ("progGeometry", "gp"), ("progHull", "hp"), ("progDomain", "dp"), ("progRayTracing", "rtp")] {
            let Some(prog) = pass.get(field) else { continue };
            let body = self.program(prog);
            if !body.is_empty() {
                let _ = write!(out, "Program \"{}\" {{\n{}}}\n", label, body);
            }
        }
        out.push_str(" }\n");
    }

    fn program(&self, prog: &UnityValue) -> String {
        let mut out = String::new();
        let mut seen = HashSet::new();
        let subs = arr(prog.get("m_SubPrograms"));
        for sub in subs {
            let blob = num(sub.get("m_BlobIndex"));
            let kind = num(sub.get("m_GpuProgramType"));
            let tiers = subs.iter().filter(|s| num(s.get("m_BlobIndex")) == blob && num(s.get("m_GpuProgramType")) == kind).count();
            let tier = (tiers > 1).then(|| num(sub.get("m_ShaderHardwareTier")));
            self.sub_program(sub, tier, &mut seen, &mut out);
        }
        for group in arr(prog.get("m_PlayerSubPrograms")) {
            for sub in arr(Some(group)) {
                self.sub_program(sub, None, &mut seen, &mut out);
            }
        }
        out
    }

    fn sub_program(&self, sub: &UnityValue, tier: Option<i64>, seen: &mut HashSet<(usize, i64, Option<i64>)>, out: &mut String) {
        let blob = num(sub.get("m_BlobIndex"));
        let kind = num(sub.get("m_GpuProgramType"));
        let Some(platform) = self.platforms.iter().position(|&p| usable(p, kind)) else { return };
        if !seen.insert((platform, blob, tier)) {
            return;
        }
        let keywords: Vec<String> = ["m_KeywordIndices", "m_GlobalKeywordIndices", "m_LocalKeywordIndices"]
            .iter()
            .flat_map(|k| arr(sub.get(k)))
            .filter_map(|i| self.keywords.get(num(Some(i)) as usize).cloned())
            .collect();
        let _ = write!(out, "SubProgram \"{} ", platform_name(self.platforms[platform]));
        if let Some(t) = tier {
            let _ = write!(out, "hw_tier{:02} ", t);
        }
        out.push_str("\" {\n");
        match self.programs.get(platform).and_then(Option::as_ref).and_then(|p| p.get(blob as usize)) {
            Some(p) => out.push_str(&export_program(&p, &keywords)),
            None => {
                let _ = write!(out, "// program {} not found", blob);
            }
        }
        out.push_str("\n}\n");
    }
}

fn properties(info: Option<&UnityValue>, out: &mut String) {
    out.push_str("Properties {\n");
    for p in arr(info.and_then(|i| i.get("m_Props"))) {
        for a in strings(p.get("m_Attributes")) {
            let _ = write!(out, "[{}] ", a);
        }
        let flags = num(p.get("m_Flags"));
        for (bit, name) in [(1, "HideInInspector"), (2, "PerRendererData"), (4, "NoScaleOffset"), (8, "Normal"), (16, "HDR"), (32, "Gamma"), (64, "NonModifiableTextureData"), (128, "MainTexture"), (256, "MainColor")] {
            if flags & bit != 0 {
                let _ = write!(out, "[{}] ", name);
            }
        }
        let def: Vec<f32> = match p.get("m_DefValue") {
            Some(UnityValue::Array(a)) => a.iter().map(|x| float(Some(x))).collect(),
            _ => (0..4).map(|i| float(p.get(&format!("m_DefValue[{}]", i)))).collect(),
        };
        let d = |i: usize| fmt_f(def.get(i).copied().unwrap_or(0.0));
        let kind = num(p.get("m_Type"));
        let type_name = match kind {
            0 => "Color".to_string(),
            1 => "Vector".to_string(),
            2 => "Float".to_string(),
            3 => format!("Range({}, {})", d(1), d(2)),
            4 => match num(p.get("m_DefTexture").and_then(|t| t.get("m_TexDim"))) {
                1 => "any",
                3 => "3D",
                4 => "Cube",
                5 => "2DArray",
                6 => "CubeArray",
                _ => "2D",
            }
            .to_string(),
            5 => "Int".to_string(),
            _ => format!("Unknown{}", kind),
        };
        let default = match kind {
            0 | 1 => format!("({},{},{},{})", d(0), d(1), d(2), d(3)),
            4 => format!("\"{}\" {{ }}", text(p.get("m_DefTexture").and_then(|t| t.get("m_DefaultName")))),
            _ => d(0),
        };
        let _ = writeln!(out, "{} (\"{}\", {}) = {}", text(p.get("m_Name")), text(p.get("m_Description")), type_name, default);
    }
    out.push_str("}\n");
}

fn tags(map: Option<&UnityValue>, indent: usize, out: &mut String) {
    let list = arr(map.and_then(|m| m.get("tags")));
    if list.is_empty() {
        return;
    }
    out.push_str(&" ".repeat(indent));
    out.push_str("Tags { ");
    for t in list {
        let _ = write!(out, "\"{}\" = \"{}\" ", text(t.get("first")), text(t.get("second")));
    }
    out.push_str("}\n");
}

fn value_of(v: Option<&UnityValue>) -> (f32, Option<&str>) {
    let val = float(v.and_then(|x| x.get("val")));
    let name = v.and_then(|x| x.get("name")).and_then(UnityValue::as_str).filter(|n| !n.is_empty() && *n != NONINIT);
    (val, name)
}

fn state_value(v: Option<&UnityValue>, default: f32, show: impl Fn(f32) -> String) -> Option<String> {
    let (val, name) = value_of(v);
    match name {
        Some(n) => Some(format!("[{}]", n)),
        None if val != default => Some(show(val)),
        None => None,
    }
}

fn compare_name(v: f32) -> String {
    ["Off", "Never", "Less", "Equal", "LEqual", "Greater", "NotEqual", "GEqual", "Always"].get(v as usize).unwrap_or(&"Always").to_string()
}

fn stencil_op_name(v: f32) -> String {
    ["Keep", "Zero", "Replace", "IncrSat", "DecrSat", "Invert", "IncrWrap", "DecrWrap"].get(v as usize).unwrap_or(&"Keep").to_string()
}

fn blend_factor(v: f32) -> String {
    ["Zero", "One", "DstColor", "SrcColor", "OneMinusDstColor", "SrcAlpha", "OneMinusSrcColor", "DstAlpha", "OneMinusDstAlpha", "SrcAlphaSaturate", "OneMinusSrcAlpha"].get(v as usize).unwrap_or(&"One").to_string()
}

fn blend_op(v: f32) -> String {
    [
        "Add", "Sub", "RevSub", "Min", "Max", "LogicalClear", "LogicalSet", "LogicalCopy", "LogicalCopyInverted", "LogicalNoop", "LogicalInvert", "LogicalAnd", "LogicalNand", "LogicalOr", "LogicalNor", "LogicalXor", "LogicalEquiv", "LogicalAndReverse", "LogicalAndInverted", "LogicalOrReverse", "LogicalOrInverted",
    ]
    .get(v as usize)
    .unwrap_or(&"Add")
    .to_string()
}

fn color_mask(v: f32) -> String {
    let m = v as i32;
    if m == 0 {
        return "0".to_string();
    }
    [(2, 'R'), (4, 'G'), (8, 'B'), (1, 'A')].iter().filter(|(bit, _)| m & bit != 0).map(|(_, c)| *c).collect()
}

fn shader_state(s: &UnityValue, out: &mut String) {
    let name = text(s.get("m_Name"));
    if !name.is_empty() {
        let _ = writeln!(out, "  Name \"{}\"", name);
    }
    let lod = num(s.get("m_LOD"));
    if lod != 0 {
        let _ = writeln!(out, "  LOD {}", lod);
    }
    tags(s.get("m_Tags"), 2, out);
    let blends: Vec<&UnityValue> = match s.get("rtBlend") {
        Some(UnityValue::Array(a)) => a.iter().collect(),
        _ => (0..8).filter_map(|i| s.get(&format!("rtBlend{}", i))).collect(),
    };
    let separate = num(s.get("rtSeparateBlend")) != 0;
    for (i, b) in blends.iter().enumerate() {
        let target = if i != 0 || separate { format!("{} ", i) } else { String::new() };
        let src = state_value(b.get("srcBlend"), 1.0, blend_factor);
        let dst = state_value(b.get("destBlend"), 0.0, blend_factor);
        let src_a = state_value(b.get("srcBlendAlpha"), 1.0, blend_factor);
        let dst_a = state_value(b.get("destBlendAlpha"), 0.0, blend_factor);
        if src.is_some() || dst.is_some() || src_a.is_some() || dst_a.is_some() {
            let f = |v: Option<String>, key: &str| v.unwrap_or_else(|| blend_factor(value_of(b.get(key)).0));
            let _ = write!(out, "  Blend {}{} {}", target, f(src, "srcBlend"), f(dst, "destBlend"));
            if src_a.is_some() || dst_a.is_some() {
                let _ = write!(out, ", {} {}", f(src_a, "srcBlendAlpha"), f(dst_a, "destBlendAlpha"));
            }
            out.push('\n');
        }
        let op = state_value(b.get("blendOp"), 0.0, blend_op);
        let op_a = state_value(b.get("blendOpAlpha"), 0.0, blend_op);
        if op.is_some() || op_a.is_some() {
            let _ = write!(out, "  BlendOp {}{}", target, op.unwrap_or_else(|| blend_op(value_of(b.get("blendOp")).0)));
            if let Some(a) = op_a {
                let _ = write!(out, ", {}", a);
            }
            out.push('\n');
        }
        if let Some(mask) = state_value(b.get("colMask"), 15.0, color_mask) {
            let _ = writeln!(out, "  ColorMask {}{}", mask, if i != 0 || separate { format!(" {}", i) } else { String::new() });
        }
    }
    if let Some(v) = state_value(s.get("alphaToMask"), 0.0, |_| "On".to_string()) {
        let _ = writeln!(out, "  AlphaToMask {}", v);
    }
    if let Some(v) = state_value(s.get("zClip"), 1.0, |v| if v == 0.0 { "Off" } else { "On" }.to_string()) {
        let _ = writeln!(out, "  ZClip {}", v);
    }
    if let Some(v) = state_value(s.get("zTest"), 4.0, compare_name) {
        let _ = writeln!(out, "  ZTest {}", v);
    }
    if let Some(v) = state_value(s.get("zWrite"), 1.0, |v| if v == 0.0 { "Off" } else { "On" }.to_string()) {
        let _ = writeln!(out, "  ZWrite {}", v);
    }
    if let Some(v) = state_value(s.get("culling"), 2.0, |v| ["Off", "Front", "Back"].get(v as usize).unwrap_or(&"Back").to_string()) {
        let _ = writeln!(out, "  Cull {}", v);
    }
    if let Some(v) = state_value(s.get("conservative"), 0.0, |_| "True".to_string()) {
        let _ = writeln!(out, "  Conservative {}", v);
    }
    let factor = state_value(s.get("offsetFactor"), 0.0, fmt_f);
    let units = state_value(s.get("offsetUnits"), 0.0, fmt_f);
    if factor.is_some() || units.is_some() {
        let _ = writeln!(out, "  Offset {}, {}", factor.unwrap_or_else(|| "0".to_string()), units.unwrap_or_else(|| "0".to_string()));
    }
    stencil(s, out);
    fog(s, out);
    if num(s.get("lighting")) != 0 {
        out.push_str("  Lighting On\n");
    }
    let id = num(s.get("gpuProgramID"));
    if id != 0 {
        let _ = writeln!(out, "  GpuProgramID {}", id);
    }
}

fn stencil(s: &UnityValue, out: &mut String) {
    let mut lines = Vec::new();
    for (key, label, default) in [("stencilRef", "Ref", 0.0), ("stencilReadMask", "ReadMask", 255.0), ("stencilWriteMask", "WriteMask", 255.0)] {
        if let Some(v) = state_value(s.get(key), default, fmt_f) {
            lines.push(format!("   {} {}", label, v));
        }
    }
    for (key, suffix) in [("stencilOp", ""), ("stencilOpFront", "Front"), ("stencilOpBack", "Back")] {
        let Some(op) = s.get(key) else { continue };
        let comp = state_value(op.get("comp"), 8.0, compare_name);
        let pass = state_value(op.get("pass"), 0.0, stencil_op_name);
        let fail = state_value(op.get("fail"), 0.0, stencil_op_name);
        let zfail = state_value(op.get("zFail"), 0.0, stencil_op_name);
        if comp.is_none() && pass.is_none() && fail.is_none() && zfail.is_none() {
            continue;
        }
        lines.push(format!("   Comp{} {}", suffix, comp.unwrap_or_else(|| compare_name(value_of(op.get("comp")).0))));
        lines.push(format!("   Pass{} {}", suffix, pass.unwrap_or_else(|| stencil_op_name(value_of(op.get("pass")).0))));
        lines.push(format!("   Fail{} {}", suffix, fail.unwrap_or_else(|| stencil_op_name(value_of(op.get("fail")).0))));
        lines.push(format!("   ZFail{} {}", suffix, zfail.unwrap_or_else(|| stencil_op_name(value_of(op.get("zFail")).0))));
    }
    if !lines.is_empty() {
        let _ = write!(out, "  Stencil {{\n{}\n  }}\n", lines.join("\n"));
    }
}

fn fog(s: &UnityValue, out: &mut String) {
    let mut lines = Vec::new();
    let mode = num(s.get("fogMode"));
    if mode >= 0 {
        lines.push(format!("   Mode {}", ["Off", "Linear", "Exp", "Exp2"].get(mode as usize).unwrap_or(&"Off")));
    }
    let color: Vec<f32> = ["x", "y", "z", "w"].iter().map(|k| value_of(s.get("fogColor").and_then(|c| c.get(k))).0).collect();
    if color.iter().any(|&c| c != 0.0) {
        lines.push(format!("   Color ({},{},{},{})", fmt_f(color[0]), fmt_f(color[1]), fmt_f(color[2]), fmt_f(color[3])));
    }
    let density = value_of(s.get("fogDensity")).0;
    if density != 0.0 {
        lines.push(format!("   Density {}", fmt_f(density)));
    }
    let (start, end) = (value_of(s.get("fogStart")).0, value_of(s.get("fogEnd")).0);
    if start != 0.0 || end != 0.0 {
        lines.push(format!("   Range {}, {}", fmt_f(start), fmt_f(end)));
    }
    if !lines.is_empty() {
        let _ = write!(out, "  Fog {{\n{}\n  }}\n", lines.join("\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn map(items: Vec<(&str, UnityValue)>) -> UnityValue {
        UnityValue::Map(items.into_iter().map(|(k, v)| (k.to_string(), v)).collect::<BTreeMap<_, _>>())
    }

    fn fv(val: f32, name: &str) -> UnityValue {
        map(vec![("val", UnityValue::Float(val)), ("name", UnityValue::String(name.to_string()))])
    }

    fn s(v: &str) -> UnityValue {
        UnityValue::String(v.to_string())
    }

    fn u32s(v: &[u32]) -> UnityValue {
        UnityValue::Array(v.iter().map(|x| UnityValue::UInt32(*x)).collect())
    }

    fn blob_entry(kind: i32, keywords: &[&str], code: &[u8]) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&202012090i32.to_le_bytes());
        d.extend_from_slice(&kind.to_le_bytes());
        d.extend_from_slice(&[0u8; 16]);
        d.extend_from_slice(&(keywords.len() as i32).to_le_bytes());
        for k in keywords {
            d.extend_from_slice(&(k.len() as i32).to_le_bytes());
            d.extend_from_slice(k.as_bytes());
            while d.len() % 4 != 0 {
                d.push(0);
            }
        }
        d.extend_from_slice(&(code.len() as i32).to_le_bytes());
        d.extend_from_slice(code);
        d
    }

    fn synthetic_shader() -> UnityValue {
        shader_with_source(b"#version 300 es\nvoid main(){}\n")
    }

    fn shader_with_source(source: &[u8]) -> UnityValue {
        shader_with_depth_test(source, 4.0)
    }

    fn shader_with_depth_test(source: &[u8], z_test: f32) -> UnityValue {
        let program = blob_entry(4, &["FOG_ON"], source);
        let mut table = Vec::new();
        table.extend_from_slice(&1u32.to_le_bytes());
        table.extend_from_slice(&0u32.to_le_bytes());
        table.extend_from_slice(&(program.len() as u32).to_le_bytes());
        table.extend_from_slice(&1u32.to_le_bytes());
        let seg0 = lz4_flex::block::compress(&table);
        let seg1 = lz4_flex::block::compress(&program);
        let mut blob = seg0.clone();
        blob.extend_from_slice(&seg1);
        let state = map(vec![
            ("m_Name", s("FORWARD")),
            ("culling", fv(0.0, "_Cull")),
            ("zWrite", fv(0.0, NONINIT)),
            ("zTest", fv(z_test, NONINIT)),
            ("rtSeparateBlend", UnityValue::Boolean(false)),
            ("rtBlend0", map(vec![("srcBlend", fv(5.0, NONINIT)), ("destBlend", fv(10.0, NONINIT)), ("srcBlendAlpha", fv(1.0, NONINIT)), ("destBlendAlpha", fv(0.0, NONINIT)), ("colMask", fv(15.0, NONINIT))])),
            ("fogMode", UnityValue::Int32(-1)),
            ("m_Tags", map(vec![("tags", UnityValue::Array(vec![map(vec![("first", s("LightMode")), ("second", s("ForwardBase"))])]))])),
        ]);
        let player = map(vec![("m_BlobIndex", UnityValue::UInt32(0)), ("m_GpuProgramType", UnityValue::Int8(4)), ("m_KeywordIndices", UnityValue::Array(vec![]))]);
        let prog = map(vec![("m_SubPrograms", UnityValue::Array(vec![])), ("m_PlayerSubPrograms", UnityValue::Array(vec![UnityValue::Array(vec![]), UnityValue::Array(vec![player])]))]);
        let pass = map(vec![("m_Type", UnityValue::Int32(0)), ("m_State", state), ("progVertex", prog)]);
        let prop = map(vec![
            ("m_Name", s("_Glossiness")),
            ("m_Description", s("Smoothness")),
            ("m_Attributes", UnityValue::Array(vec![])),
            ("m_Type", UnityValue::Int32(3)),
            ("m_Flags", UnityValue::UInt32(0)),
            ("m_DefValue[0]", UnityValue::Float(0.5)),
            ("m_DefValue[1]", UnityValue::Float(0.0)),
            ("m_DefValue[2]", UnityValue::Float(1.0)),
            ("m_DefValue[3]", UnityValue::Float(0.0)),
        ]);
        let parsed = map(vec![
            ("m_Name", s("Test/Shader")),
            ("m_PropInfo", map(vec![("m_Props", UnityValue::Array(vec![prop]))])),
            ("m_SubShaders", UnityValue::Array(vec![map(vec![("m_LOD", UnityValue::Int32(200)), ("m_Passes", UnityValue::Array(vec![pass]))])])),
            ("m_FallbackName", s("Diffuse")),
        ]);
        map(vec![
            ("m_Name", s("")),
            ("m_ParsedForm", parsed),
            ("platforms", u32s(&[9])),
            ("offsets", UnityValue::Array(vec![u32s(&[0, seg0.len() as u32])])),
            ("compressedLengths", UnityValue::Array(vec![u32s(&[seg0.len() as u32, seg1.len() as u32])])),
            ("decompressedLengths", UnityValue::Array(vec![u32s(&[table.len() as u32, program.len() as u32])])),
            ("compressedBlob", UnityValue::Bytes(blob)),
        ])
    }

    #[test]
    fn finds_discard_in_compressed_gl_sources() {
        assert!(source_discards(&shader_with_source(b"#version 300 es\nvoid main(){ if(a){discard;} }\n")).any);
        assert_eq!(source_discards(&synthetic_shader()), Discards::default());
    }

    #[test]
    fn tells_shaders_that_always_discard_from_those_with_a_discarding_variant() {
        const CUTS: &str = "#ifdef VERTEX\n#endif\n#ifdef FRAGMENT\nvoid main(){ if(a){discard;} }\n#endif\n";
        const DRAWS: &str = "#ifdef VERTEX\n#endif\n#ifdef FRAGMENT\nvoid main(){}\n#endif\n";
        let discards = |parts: &[&str]| source_discards(&shader_with_source(parts.concat().as_bytes()));
        assert_eq!(discards(&[CUTS, CUTS]), Discards { any: true, all: true, doubles: false });
        assert_eq!(discards(&[CUTS, DRAWS]), Discards { any: true, all: false, doubles: false });
        assert_eq!(discards(&[DRAWS, DRAWS]), Discards::default());
        const DOUBLES: &str = "#ifdef VERTEX\n#endif\n#ifdef FRAGMENT\nvoid main(){ c = a * vec3(2.0, 2.0, 2.0) + vec3(0.0549999997, 0.0549999997, 0.0549999997); }\n#endif\n";
        assert!(discards(&[DOUBLES, DOUBLES]).doubles);
        assert!(!discards(&[DOUBLES, DRAWS]).doubles);
        assert!(!discards(&[DRAWS, DOUBLES]).doubles);
    }

    #[test]
    fn tells_shaders_whose_alpha_never_comes_from_a_texture() {
        let is_flat = |body: &str| has_flat_alpha(&shader_with_source(format!("#ifdef VERTEX\n#endif\n#ifdef FRAGMENT\nvoid main(){{\n{body}\n}}\n#endif\n").as_bytes()));
        assert!(is_flat("    SV_Target0.xyz = u_xlat0.xyz;\n    SV_Target0.w = _Fade.w;"));
        assert!(is_flat("    SV_TARGET0.w = 1.0;"));
        assert!(!is_flat("    SV_Target0.w = u_xlat0.w;"));
        assert!(!is_flat("    SV_Target0.w = vs_COLOR0.w;"));
        assert!(!is_flat("    SV_Target0 = u_xlat0;"));
        assert!(!is_flat("    if(u_xlatb0){discard;}\n    SV_Target0.w = _Fade.w;"));
        assert!(!is_flat("    SV_Target0.xyz = u_xlat0.xyz;"));
        let after_depth_pass = |z_test: f32| has_flat_alpha(&shader_with_depth_test(b"#ifdef FRAGMENT\nvoid main(){\n    SV_Target0.w = _Fade.w;\n}\n#endif\n", z_test));
        assert!(after_depth_pass(3.0));
        assert!(!after_depth_pass(5.0));
    }

    #[test]
    fn reconstructs_shaderlab_from_parsed_form() {
        let shader = synthetic_shader();
        let version: UnityVersion = "2022.3.10f1".parse().unwrap();
        let out = shader_text(&shader, &version).unwrap();
        assert_eq!(shader_name(&shader).as_deref(), Some("Test/Shader"));
        assert!(out.contains("Shader \"Test/Shader\" {"));
        assert!(out.contains("_Glossiness (\"Smoothness\", Range(0, 1)) = 0.5"));
        assert!(out.contains(" LOD 200"));
        assert!(out.contains("  Name \"FORWARD\""));
        assert!(out.contains("Tags { \"LightMode\" = \"ForwardBase\" }"));
        assert!(out.contains("  Blend SrcAlpha OneMinusSrcAlpha\n"));
        assert!(out.contains("  Cull [_Cull]\n"));
        assert!(out.contains("  ZWrite Off\n"));
        assert!(!out.contains("ZTest"));
        assert!(out.contains("SubProgram \"gles3 \" {\nKeywords { \"FOG_ON\" }\n\"#version 300 es"));
        assert!(out.contains("Fallback \"Diffuse\""));
    }

    #[test]
    fn plain_script_is_returned_as_is() {
        let shader = map(vec![("m_Name", s("Old")), ("m_Script", s("Shader \"Old\" {}"))]);
        assert_eq!(shader_text(&shader, &UnityVersion::empty()).as_deref(), Some("Shader \"Old\" {}"));
    }
}
