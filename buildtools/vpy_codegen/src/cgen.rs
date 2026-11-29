//! VPy → C, for the uvm2 target (`[uvm2] backend = "c"` in the `.vpyproj`).
//!
//! The ARM backend is a stack machine: every operand goes through r0 and the
//! stack, every global through a literal pool and a load. A program the size of a
//! real game comes out about three times bigger than the same game written in C,
//! and a `.um2` runs from the cartridge's SRAM, code and all. This backend writes
//! the unified program as C instead and lets gcc compile it, against the same
//! runtime C games use: libvpy (the SDK's vpy.c, `vpy_run(setup, loop)`) and, for
//! the 3D/effects/jukebox builtins, the C bridge the ARM backend calls too.
//!
//! The semantics are the ARM backend's, construct by construct: every scalar is a
//! 32-bit signed integer that wraps (the file is compiled with `-fwrapv`); `/`
//! and `//` truncate (sdiv), `%` is a - (a / b) * b; comparisons give 0 or 1,
//! `a and b` gives 0 or 1, `a or b` gives 1 when a is true and b otherwise; arrays
//! keep their declared element type (unknown ones are 16-bit, as on ARM); a
//! `for` re-tests `var < end` on every pass and steps by its literal step (1 when
//! the step is not a literal); `switch` compares case by case; strings are
//! pointers held in integers; a function's name is its address.

use crate::arm::three_d::{AssetData, CPart, Lowered};
use crate::m6809::context::VarSize;
use crate::m6809::frames::Frame;
use crate::{AssetInfo, AssetType};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use vpy_parser::{AssignTarget, BinOp, CallInfo, CmpOp, Expr, Item, LogicOp, Module, Stmt};

/// What the C backend writes: one C file, and what it needs from the build.
pub struct GeneratedC {
    pub c_source: String,
    /// The program calls a jukebox builtin (vpy_jukebox.c goes in).
    pub uses_jukebox: bool,
    /// Files for the SD card, by their path on it ("VRECPLAY/BADAPPLE.VRT"): the recordings the
    /// program reads off the card (LOAD_RECORDING) instead of carrying them in its image.
    pub card_files: Vec<(String, Vec<u8>)>,
}

/// THE RECORDINGS THAT LIVE ON THE CARD: the ones a LOAD_RECORDING("name") names. They are not
/// linked into the image -- a whole vectorised video is megabytes, and a .um2 runs from the
/// UVMC2's SRAM -- but written as `<JUKEBOX_DIR>/<NAME>.VRT` for the card, in the same bytes
/// the linked table has, and loaded into the cartridge's PSRAM at run time (vpy_jukebox.c,
/// vpyj_rec_load). DRAW_RECORDING then draws the loaded copy, and nothing while it loads.
/// Returns (the card folder, the names). The file name is the recording's, so it must be one
/// the card's 8.3 reader finds.
fn card_recordings(module: &Module) -> Result<(String, BTreeSet<String>), String> {
    let (mut dir, mut names, mut bad) = (String::new(), BTreeSet::new(), Vec::new());
    crate::m6809::ast_walk::for_each_call(module, |c| {
        if let [Expr::StringLit(s)] = c.args.as_slice() {
            if c.name.eq_ignore_ascii_case("JUKEBOX_DIR") {
                dir = s.clone();
            } else if c.name.eq_ignore_ascii_case("LOAD_RECORDING") {
                if s.is_empty() || s.len() > 8 || !s.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
                    bad.push(format!("LOAD_RECORDING(\"{s}\"): the recording's name is its file on the card (NAME.VRT): up to 8 letters, digits or _"));
                } else {
                    names.insert(s.clone());
                }
            }
        }
    });
    if !bad.is_empty() {
        return Err(bad.join("\n"));
    }
    Ok((dir, names))
}

#[derive(Clone)]
enum Global {
    Scalar,
    Array { elem: VarSize, len: usize },
    Strings { len: usize },
}

struct Gen<'a> {
    assets: &'a [AssetInfo],
    consts: HashMap<String, i64>,
    globals: HashMap<String, Global>,
    functions: HashMap<String, usize>,
    /// a struct's field arrays (`TIE__X`, `TIE__Y`, ...) put back together as one C array of
    /// structs: field array → (struct array, member)
    aos: HashMap<String, (String, String)>,
    frames: BTreeMap<String, Frame>,
    /// the slot names (upper case) of the function being written
    cur_slots: BTreeSet<String>,
    /// assets the program names, by kind
    vecs: BTreeSet<String>,
    sfx: BTreeSet<String>,
    music: BTreeSet<String>,
    mesh_data: BTreeSet<String>,
    scenes: BTreeSet<String>,
    /// LOAD_LEVEL's and SPAWN_ENEMIES' levels, DRAW_ANIM's, PLAY_NOTE's and DRAW_RECORDING's assets
    levels: BTreeSet<String>,
    enemy_levels: BTreeSet<String>,
    anims: BTreeSet<String>,
    instrs: BTreeSet<String>,
    recs: BTreeSet<String>,
    /// prototypes of the C functions the builtins call (name → arity)
    externs: BTreeMap<String, usize>,
    tmp: usize,
    errors: Vec<String>,
}

fn up(name: &str) -> String {
    name.to_uppercase()
}

fn c_type(v: VarSize) -> &'static str {
    match (v.bytes, v.signed) {
        (1, false) => "uint8_t",
        (1, true) => "int8_t",
        (2, false) => "uint16_t",
        (2, true) => "int16_t",
        (_, false) => "uint32_t",
        _ => "int32_t",
    }
}

fn c_string(s: &str) -> String {
    let mut out = String::from("\"");
    for b in s.bytes() {
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            0x20..=0x7e => out.push(b as char),
            _ => {
                let _ = write!(out, "\\{:03o}", b);
            }
        }
    }
    out.push('"');
    out
}

fn asset_sym(name: &str) -> String {
    name.to_uppercase().replace(['-', ' ', '.'], "_")
}

/// DRAW_ANIM on libvpy's descriptor (vpy.c, vpy_draw_anim), with a state per .vanim that takes one
/// tick a frame: libvpy shares ONE cursor between every call, so three animations drawn in a
/// frame ran three times too fast -- what the ARM backend fixed in ab668caa. Same tick, advance,
/// loop and freeze as vpy_draw_anim, line for line.
const ANIM_C: &str = r#"
typedef struct { int fi, tl; uint32_t last; } VpycAnim;
static uint32_t vpyc_frame;
static int vpyc_u16(const unsigned char *p) { return (int)((uint16_t)p[0] | ((uint16_t)p[1] << 8)); }
static __attribute__((unused)) void vpyc_draw_anim(VpycAnim *st, const unsigned char *anim,
                           const unsigned char *const *sprites, int32_t x, int32_t y, int32_t mirror)
{
    int fc = anim[0], loop = anim[1], nb = anim[2], mir = mirror ? 1 : 0;
    if (fc <= 0) return;
    const unsigned char *offs = anim + 4 + nb * 2;
    for (int b = 0; b < nb; b++) {
        const unsigned char *v = sprites[vpyc_u16(anim + 4 + b * 2)];
        if (v) vpy_draw_vector_ex(v, x, y, mir, 0);
    }
    if (st->last != vpyc_frame || st->tl == 0) {
        st->last = vpyc_frame;
        if (st->tl == 0) {
            st->fi = 0;
            st->tl = anim[vpyc_u16(offs)];
            if (st->tl < 1) st->tl = 1;
        } else if (--st->tl <= 0) {
            if (++st->fi >= fc) {
                if (loop) st->fi = 0;
                else { st->fi = fc - 1; st->tl = 1; goto draw; }
            }
            st->tl = anim[vpyc_u16(offs + st->fi * 2)];
            if (st->tl < 1) st->tl = 1;
        }
    }
draw:;
    const unsigned char *fp = anim + vpyc_u16(offs + st->fi * 2);
    for (int k = 0; k < fp[1]; k++) {
        const unsigned char *v = sprites[vpyc_u16(fp + 2 + k * 2)];
        if (v) vpy_draw_vector_ex(v, x, y, mir, 0);
    }
}
"#;

thread_local! {
    /// The C functions a builtin may call that return void (set_c_prototypes).
    static VOID_FNS: std::cell::RefCell<std::collections::HashSet<String>> = Default::default();
}

/// THE C FUNCTIONS THAT RETURN VOID, read off their prototypes: vpy_cli passes the runtime it
/// ships (vpy3d_bridge.c, vpy_jukebox.c, vpy_save.c) and the pinned SDK's vpy-c/include/*.h.
/// A builtin's C function was declared `int32_t f(int32_t...)` whatever it returned; on ARM a
/// void function's r0 is just ignored, but WebAssembly checks every direct call against the
/// definition's signature and traps (picnic_panic's web build: vpyx_bone_init). A void one is
/// now declared void and called as `(f(...), 0)`.
pub fn set_c_prototypes(text: &str) {
    let mut set = std::collections::HashSet::new();
    for line in text.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("void ") else { continue };
        let rest = rest.trim_start();
        let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        if !name.is_empty() && rest[name.len()..].trim_start().starts_with('(') {
            set.insert(name);
        }
    }
    VOID_FNS.with(|v| *v.borrow_mut() = set);
}

fn returns_void(f: &str) -> bool {
    VOID_FNS.with(|v| v.borrow().contains(f))
}

fn bytes_c(name: &str, bytes: &[u8]) -> String {
    let mut s = format!("static const unsigned char {name}[] __attribute__((aligned(4))) = {{\n");
    for chunk in bytes.chunks(16) {
        s.push_str("    ");
        for b in chunk {
            let _ = write!(s, "0x{b:02X},");
        }
        s.push('\n');
    }
    if bytes.is_empty() {
        s.push_str("    0\n");
    }
    s.push_str("};\n");
    s
}

impl<'a> Gen<'a> {
    fn err(&mut self, line: usize, msg: String) {
        self.errors.push(format!("line {line}: {msg}"));
    }

    fn is_local(&self, name: &str) -> bool {
        self.cur_slots.contains(&up(name))
    }

    fn local(name: &str) -> String {
        format!("l_{}", name.to_lowercase())
    }

    // ---- expressions ---------------------------------------------------------

    fn expr(&mut self, e: &Expr) -> String {
        match e {
            Expr::Number(n) => {
                if *n == i32::MIN {
                    "(-2147483647 - 1)".to_string()
                } else {
                    format!("{n}")
                }
            }
            Expr::StringLit(s) => format!("((int32_t)(intptr_t){})", c_string(s)),
            Expr::Ident(id) => self.ident(&id.name, id.source_line),
            Expr::Binary { op, left, right } => {
                let (l, r) = (self.expr(left), self.expr(right));
                binop(*op, &l, &r)
            }
            Expr::Compare { op, left, right } => {
                let (l, r) = (self.expr(left), self.expr(right));
                let o = match op {
                    CmpOp::Eq => "==",
                    CmpOp::Ne => "!=",
                    CmpOp::Lt => "<",
                    CmpOp::Le => "<=",
                    CmpOp::Gt => ">",
                    CmpOp::Ge => ">=",
                };
                format!("((int32_t)({l} {o} {r}))")
            }
            Expr::Logic { op, left, right } => {
                let (l, r) = (self.expr(left), self.expr(right));
                match op {
                    LogicOp::And => format!("((int32_t)(({l}) && ({r})))"),
                    // as on ARM: 1 when the left side is true, else the right side's value
                    LogicOp::Or => format!("(({l}) ? 1 : ({r}))"),
                }
            }
            Expr::Not(x) => format!("((int32_t)!({}))", self.expr(x)),
            Expr::BitNot(x) => format!("(~({}))", self.expr(x)),
            Expr::Index { target, index } => {
                let i = self.expr(index);
                match self.array_access(target, &i) {
                    Ok((lv, strings)) => {
                        if strings {
                            format!("((int32_t)(intptr_t){lv})")
                        } else {
                            format!("((int32_t){lv})")
                        }
                    }
                    Err(m) => {
                        self.errors.push(m);
                        "0".into()
                    }
                }
            }
            Expr::Call(info) => self.call(info),
            Expr::MethodCall(m) => {
                let t = self.expr(&m.target);
                let args: Vec<String> = m.args.iter().map(|a| self.expr(a)).collect();
                match (m.method_name.as_str(), args.as_slice()) {
                    ("abs", []) => format!("vpy_abs({t})"),
                    ("min", [a]) => format!("vpy_min({t}, {a})"),
                    ("max", [a]) => format!("vpy_max({t}, {a})"),
                    ("clamp", [lo, hi]) => format!("vpy_clamp({t}, {lo}, {hi})"),
                    (other, _) => {
                        self.err(m.source_line, format!("unsupported method call .{other}()"));
                        "0".into()
                    }
                }
            }
            Expr::List(_) => {
                self.errors.push("a list is only a global's or a constant's value".into());
                "0".into()
            }
            Expr::StructInit { struct_name, source_line, .. } => {
                self.err(*source_line, format!("`{struct_name}(...)` outside a global's value"));
                "0".into()
            }
            Expr::FieldAccess { field, source_line, .. } => {
                self.err(*source_line, format!("field access `.{field}` was not lowered"));
                "0".into()
            }
        }
    }

    fn ident(&mut self, name: &str, line: usize) -> String {
        let u = up(name);
        if self.is_local(name) {
            return Self::local(name);
        }
        if let Some(v) = self.consts.get(&u) {
            return format!("((int32_t){v})");
        }
        if self.functions.contains_key(&u) {
            if u == "MAIN" || u == "LOOP" {
                self.err(line, format!("`{name}` cannot be used as a value"));
            }
            return format!("((int32_t)(intptr_t)F_{u})");
        }
        match self.globals.get(&u) {
            Some(Global::Scalar) => format!("G_{u}"),
            Some(_) => format!("((int32_t)(intptr_t)G_{u})"),
            None => {
                self.err(line, format!("`{name}` is not defined"));
                "0".into()
            }
        }
    }

    /// The C lvalue of `target[index]`, and whether its elements are strings.
    fn array_access(&mut self, target: &Expr, index: &str) -> Result<(String, bool), String> {
        if let Expr::Ident(id) = target {
            if !self.is_local(&id.name) {
                if let Some((base, member)) = self.aos.get(&up(&id.name)) {
                    return Ok((format!("G_{base}[{index}].{member}"), false));
                }
                match self.globals.get(&up(&id.name)) {
                    Some(Global::Array { .. }) => return Ok((format!("G_{}[{index}]", up(&id.name)), false)),
                    Some(Global::Strings { .. }) => return Ok((format!("G_{}[{index}]", up(&id.name)), true)),
                    _ => {}
                }
            }
        }
        // an address held in a variable: the element type the ARM backend gives it
        let elem = crate::arm::arrays::of(target);
        let base = self.expr(target);
        Ok((format!("(({} *)(intptr_t)({base}))[{index}]", c_type(elem)), false))
    }

    fn need(&mut self, f: &str, arity: usize) {
        self.externs.insert(f.to_string(), arity);
    }

    fn asset_name<'b>(&mut self, info: &'b CallInfo, i: usize, kind: AssetType, what: &str) -> Option<&'b str> {
        match info.args.get(i) {
            Some(Expr::StringLit(s)) => {
                if !self.assets.iter().any(|a| a.asset_type == kind && a.name == *s) {
                    self.err(info.source_line, format!("{what} \"{s}\" not found"));
                }
                Some(s.as_str())
            }
            _ => {
                self.err(info.source_line, format!("`{}()` needs the {what}'s name as a string literal", info.name));
                None
            }
        }
    }

    fn call(&mut self, info: &CallInfo) -> String {
        let u = up(&info.name);
        // a call through a variable holding a function's address
        let indirect = self.is_local(&info.name)
            || (!self.functions.contains_key(&u) && matches!(self.globals.get(&u), Some(Global::Scalar)));
        if indirect {
            let f = self.ident(&info.name, info.source_line);
            let args: Vec<String> = info.args.iter().map(|a| self.expr(a)).collect();
            let ty = vec!["int32_t"; args.len()].join(", ");
            let ty = if ty.is_empty() { "void".to_string() } else { ty };
            return format!("((int32_t (*)({ty}))(intptr_t)({f}))({})", args.join(", "));
        }
        if let Some(&arity) = self.functions.get(&u) {
            if arity != info.args.len() {
                self.err(info.source_line, format!("`{}()` takes {arity} arguments, got {}", info.name, info.args.len()));
            }
            let args: Vec<String> = info.args.iter().map(|a| self.expr(a)).collect();
            return format!("F_{u}({})", args.join(", "));
        }
        // the 3D / effects / jukebox builtins: the C bridge, as from the ARM backend
        if let Some(lowered) = crate::arm::three_d::lower_call(info) {
            return match lowered {
                Err(m) => {
                    self.errors.push(m);
                    "0".into()
                }
                Ok(Lowered::Slot(n)) => format!("((int32_t){n})"),
                Ok(Lowered::Call(c_fn, parts)) => self.bridge_call(c_fn, parts),
            };
        }
        self.core_builtin(info)
    }

    /// `c_fn(a0..a3)` with the arguments past the fourth in vpyx_args[], every
    /// argument evaluated first (a nested builtin uses vpyx_args[] too).
    fn bridge_call(&mut self, c_fn: &str, parts: Vec<CPart>) -> String {
        let mut vals = Vec::new();
        for p in parts {
            vals.push(match p {
                CPart::Expr(e) => self.expr(e),
                CPart::Imm(n) => format!("{n}"),
                CPart::Data(kind, name) => {
                    let s = asset_sym(&name);
                    match kind {
                        AssetData::Vec => {
                            self.vecs.insert(name.clone());
                            format!("((int32_t)(intptr_t){s}_vec)")
                        }
                        AssetData::Mesh => {
                            self.mesh_data.insert(name.clone());
                            format!("((int32_t)(intptr_t){s}_vmesh)")
                        }
                        AssetData::Scene => {
                            self.scenes.insert(name.clone());
                            format!("((int32_t)(intptr_t){s}_vscene)")
                        }
                        AssetData::SceneMeshes => format!("((int32_t)(intptr_t){s}_vscene_meshes)"),
                    }
                }
            });
        }
        self.need(c_fn, vals.len().min(4));
        if vals.len() <= 4 {
            // nothing goes through vpyx_args[]: a plain call
            if returns_void(c_fn) {
                return format!("({c_fn}({}), (int32_t)0)", vals.join(", "));
            }
            return format!("((int32_t){c_fn}({}))", vals.join(", "));
        }
        let mut s = String::from("({ ");
        let mut names = Vec::new();
        for v in &vals {
            self.tmp += 1;
            let t = format!("_t{}", self.tmp);
            let _ = write!(s, "int32_t {t} = {v}; ");
            names.push(t);
        }
        for (k, t) in names.iter().enumerate().skip(4) {
            let _ = write!(s, "vpyx_args[{}] = {t}; ", k - 4);
        }
        let regs: Vec<&String> = names.iter().take(4).collect();
        let regs = regs.iter().map(|x| x.as_str()).collect::<Vec<_>>().join(", ");
        if returns_void(c_fn) {
            let _ = write!(s, "{c_fn}({regs}); (int32_t)0; }})");
        } else {
            let _ = write!(s, "(int32_t){c_fn}({regs}); }})");
        }
        s
    }

    /// The 2D builtins, on libvpy (vpy.h): the same calls a C game makes.
    fn core_builtin(&mut self, info: &CallInfo) -> String {
        let u = up(&info.name);
        let line = info.source_line;
        let n = info.args.len();
        let arg = |g: &mut Self, i: usize| -> String {
            match info.args.get(i) {
                Some(e) => g.expr(e),
                None => "0".into(),
            }
        };
        let want = |g: &mut Self, k: usize| -> bool {
            if n != k {
                g.err(line, format!("`{}()` takes {k} arguments, got {n}", info.name));
                false
            } else {
                true
            }
        };
        // libvpy functions with only integer arguments: name, C function, arity
        const PLAIN: &[(&str, &str, usize, bool)] = &[
            // (VPy name, C function, arguments, returns a value)
            ("DRAW_LINE", "vpy_draw_line", 5, false),
            ("DRAW_RECT", "vpy_draw_rect", 5, false),
            ("DRAW_FILLED_RECT", "vpy_draw_filled_rect", 5, false),
            ("DRAW_CIRCLE", "vpy_draw_circle", 4, false),
            ("DRAW_ELLIPSE", "vpy_draw_ellipse", 5, false),
            ("MOVE", "vpy_move", 2, false),
            ("SET_INTENSITY", "vpy_set_intensity", 1, false),
            ("SET_TEXT_SIZE", "vpy_set_text_size", 1, false),
            ("PRINT_NUMBER", "vpy_print_number", 3, false),
            ("J1_X", "vpy_j1_x", 0, true),
            ("J1_Y", "vpy_j1_y", 0, true),
            ("STOP_MUSIC", "vpy_stop_music", 0, false),
            ("SQRT", "vpy_sqrt", 1, true),
            ("ABS", "vpy_abs", 1, true),
            ("MIN", "vpy_min", 2, true),
            ("MAX", "vpy_max", 2, true),
            ("CLAMP", "vpy_clamp", 3, true),
            ("SIN", "vpy_sin", 1, true),
            ("COS", "vpy_cos", 1, true),
            ("ATAN2", "vpy_atan2", 2, true),
            ("RAND", "vpy_rand", 0, true),
            ("RAND_RANGE", "vpy_rand_range", 2, true),
            ("BEEP", "vpy_beep", 1, false),
            // the level and its camera, the enemies (vpy.h; the data: LOAD_LEVEL, SPAWN_ENEMIES)
            ("SHOW_LEVEL", "vpy_show_level", 0, false),
            ("UPDATE_LEVEL", "vpy_update_level", 0, false),
            ("SET_CAMERA_X", "vpy_set_camera_x", 1, false),
            ("SET_CAMERA_Y", "vpy_set_camera_y", 1, false),
            ("GET_CAMERA_X", "vpy_get_camera_x", 0, true),
            ("GET_CAMERA_Y", "vpy_get_camera_y", 0, true),
            ("GET_LEVEL_FLOOR_Y", "vpy_get_level_floor_y", 0, true),
            ("UPDATE_ENEMIES", "vpy_update_enemies", 0, false),
            ("DRAW_ENEMIES", "vpy_draw_enemies", 0, false),
            ("KILL_ENEMY", "vpy_kill_enemy", 1, false),
            ("GET_ENEMY_ACTIVE", "vpy_get_enemy_active", 1, true),
            ("GET_ENEMY_X", "vpy_get_enemy_x", 1, true),
            ("GET_ENEMY_Y", "vpy_get_enemy_y", 1, true),
            ("GET_ENEMY_STATE", "vpy_get_enemy_state", 1, true),
            ("SET_ENEMY_X", "vpy_set_enemy_x", 2, false),
            ("SET_ENEMY_Y", "vpy_set_enemy_y", 2, false),
            ("SET_ENEMY_STATE", "vpy_set_enemy_state", 2, false),
            ("SET_ENEMY_DIR", "vpy_set_enemy_dir", 2, false),
        ];
        if let Some(&(_, f, k, value)) = PLAIN.iter().find(|p| p.0 == u) {
            if !want(self, k) {
                return "0".into();
            }
            let args: Vec<String> = (0..k).map(|i| arg(self, i)).collect();
            let call = format!("{f}({})", args.join(", "));
            return if value { format!("((int32_t){call})") } else { format!("({call}, 0)") };
        }
        match u.as_str() {
            "J1_BUTTON_1" | "J1_BUTTON_2" | "J1_BUTTON_3" | "J1_BUTTON_4" => {
                let k = &u[10..];
                format!("((int32_t)vpy_j1_button({k}))")
            }
            // Text for the IDE's debugger: RTT on the rp2350 cartridge, nothing elsewhere
            // (sdk_rp2350.c, vpy_log)
            "DEBUG_PRINT" => {
                if !want(self, 1) {
                    return "0".into();
                }
                let v = arg(self, 0);
                format!("(vpy_debug_print((int32_t)({v})), 0)")
            }
            "DEBUG_PRINT_LABELED" => {
                if !want(self, 2) {
                    return "0".into();
                }
                let (l, v) = (arg(self, 0), arg(self, 1));
                format!("(vpy_debug_print_labeled((const char *)(intptr_t)({l}), (int32_t)({v})), 0)")
            }
            "DEBUG_PRINT_STR" => {
                if !want(self, 1) {
                    return "0".into();
                }
                let t = arg(self, 0);
                format!("(vpy_debug_print_str((const char *)(intptr_t)({t})), 0)")
            }
            "PRINT_TEXT" => {
                if !want(self, 3) {
                    return "0".into();
                }
                let (x, y, s) = (arg(self, 0), arg(self, 1), arg(self, 2));
                format!("(vpy_print_text({x}, {y}, (const char *)(intptr_t)({s})), 0)")
            }
            "DRAW_VECTOR" | "DRAW_VECTOR_EX" => {
                let k = if u == "DRAW_VECTOR" { 3 } else { 5 };
                if !want(self, k) {
                    return "0".into();
                }
                let Some(name) = self.asset_name(info, 0, AssetType::Vector, "vector") else { return "0".into() };
                self.vecs.insert(name.to_string());
                let rest: Vec<String> = (1..k).map(|i| arg(self, i)).collect();
                let f = if u == "DRAW_VECTOR" { "vpy_draw_vector" } else { "vpy_draw_vector_ex" };
                format!("({f}({}_vec, {}), 0)", asset_sym(name), rest.join(", "))
            }
            // a sprite turned about its centre: libvpy's vpy_draw_vector_rot, in VPy's own
            // angle unit (the one SIN/COS take), as the ARM backend draws it; with a mirror
            // and an intensity (4 to 6 arguments, as the manual says) vpy_draw_vector_rot_ex
            "DRAW_VECTOR_ROT" => {
                if !(4..=7).contains(&n) {
                    self.err(line, format!("`{}()` takes 4 to 7 arguments, got {n}", info.name));
                    return "0".into();
                }
                let Some(name) = self.asset_name(info, 0, AssetType::Vector, "vector") else { return "0".into() };
                self.vecs.insert(name.to_string());
                let rest: Vec<String> = (1..4).map(|i| arg(self, i)).collect();
                // (a 7th argument, the scale, is the ARM backend's: libvpy has none, so the
                // sprite is drawn at its own size and the scale is ignored)
                if n == 4 {
                    format!("(vpy_draw_vector_rot({}_vec, {}), 0)", asset_sym(name), rest.join(", "))
                } else {
                    let mirror = arg(self, 4);
                    let intensity = if n == 6 { arg(self, 5) } else { "0".to_string() };
                    format!("(vpy_draw_vector_rot_ex({}_vec, {}, {mirror}, {intensity}), 0)", asset_sym(name), rest.join(", "))
                }
            }
            "PLAY_SFX" => {
                if !want(self, 1) {
                    return "0".into();
                }
                let Some(name) = self.asset_name(info, 0, AssetType::Sfx, "sound effect") else { return "0".into() };
                self.sfx.insert(name.to_string());
                format!("(vpy_play_sfx({}_sfx), 0)", asset_sym(name))
            }
            "PLAY_MUSIC" => {
                if !want(self, 1) {
                    return "0".into();
                }
                let Some(name) = self.asset_name(info, 0, AssetType::Music, "music") else { return "0".into() };
                self.music.insert(name.to_string());
                format!("(vpy_play_music({}_music), 0)", asset_sym(name))
            }
            "MUL_SHR" => {
                if !want(self, 3) {
                    return "0".into();
                }
                let (a, b, s) = (arg(self, 0), arg(self, 1), arg(self, 2));
                format!("((int32_t)(((int64_t)({a}) * (int64_t)({b})) >> ({s})))")
            }
            "LEN" => match info.args.as_slice() {
                [Expr::Ident(id)] => match self.globals.get(&up(&id.name)) {
                    Some(Global::Array { len, .. }) | Some(Global::Strings { len }) => format!("((int32_t){len})"),
                    _ => {
                        self.err(line, "len() needs the name of a global array".into());
                        "0".into()
                    }
                },
                _ => {
                    self.err(line, "len() needs the name of a global array".into());
                    "0".into()
                }
            },
            // A LEVEL: its position-independent image and the table of the .vec its objects draw
            // (levelres::compile_vplay_file_to_c_bytes, as `compile-asset <x>.vplay --format c`).
            "LOAD_LEVEL" => {
                if !want(self, 1) {
                    return "0".into();
                }
                let Some(name) = self.asset_name(info, 0, AssetType::Level, "level") else { return "0".into() };
                self.levels.insert(name.to_string());
                let s = asset_sym(name);
                format!("(vpy_load_level({s}_level, {s}_level_sprites), 0)")
            }
            // A level's enemies: the image vpy_spawn_enemies reads and its sprite table
            // (levelres::compile_enemies_to_c_bytes, the same bytes as the PiTrex build's).
            "SPAWN_ENEMIES" => {
                if !want(self, 1) {
                    return "0".into();
                }
                let Some(name) = self.asset_name(info, 0, AssetType::Level, "level") else { return "0".into() };
                self.enemy_levels.insert(name.to_string());
                let s = asset_sym(name);
                format!("(vpy_spawn_enemies({s}_enemies, {s}_enemy_sprites), 0)")
            }
            // DRAW_ANIM(name, x, y[, mirror[, scale[, speed]]]): its own state, one tick a frame
            // (vpyc_draw_anim below). SCALE AND SPEED ARE NOT HONOURED HERE: libvpy draws a .vec
            // at its own size (draw_vec_stream takes no scale) and ticks once a frame. Their
            // arguments are still evaluated, for their side effects; the picture is unscaled.
            "DRAW_ANIM" => {
                if !(3..=6).contains(&n) {
                    self.err(line, format!("`DRAW_ANIM()` takes 3 to 6 arguments, got {n}"));
                    return "0".into();
                }
                let Some(name) = self.asset_name(info, 0, AssetType::Animation, "animation") else { return "0".into() };
                self.anims.insert(name.to_string());
                let s = asset_sym(name);
                let (x, y) = (arg(self, 1), arg(self, 2));
                let m = if n == 4 { arg(self, 3) } else { "0".into() };
                let rest: Vec<String> = (4..n).map(|i| format!("(void)({}), ", arg(self, i))).collect();
                format!("({}vpyc_draw_anim(&{s}_anim_state, {s}_anim, {s}_anim_sprites, {x}, {y}, {m}), 0)", rest.join(""))
            }
            "PLAY_NOTE" => {
                if !want(self, 3) {
                    return "0".into();
                }
                let Some(name) = self.asset_name(info, 0, AssetType::Instrument, "instrument") else { return "0".into() };
                self.instrs.insert(name.to_string());
                let s = asset_sym(name);
                let (ch, note) = (arg(self, 1), arg(self, 2));
                format!("(vpy_play_note({s}_instr, {ch}, {note}), 0)")
            }
            "DRAW_RECORDING" => {
                if !want(self, 5) {
                    return "0".into();
                }
                let Some(name) = self.asset_name(info, 0, AssetType::Recording, "recording") else { return "0".into() };
                self.recs.insert(name.to_string());
                let s = asset_sym(name);
                let a: Vec<String> = (1..5).map(|i| arg(self, i)).collect();
                format!("(vpy_draw_recording({s}_vrec, {}), 0)", a.join(", "))
            }
            // the frame's housekeeping: vpy_run does it every frame already
            "WAIT_RECAL" | "UPDATE_BUTTONS" | "AUDIO_UPDATE" | "MUSIC_UPDATE" => "0".into(),
            _ => {
                self.err(line, format!("`{}()` is not available with the C backend (uvm2) yet", info.name));
                "0".into()
            }
        }
    }

    // ---- statements ----------------------------------------------------------

    fn block(&mut self, body: &[Stmt], out: &mut String, ind: usize) {
        for s in body {
            self.stmt(s, out, ind);
        }
    }

    fn assign_target(&mut self, t: &AssignTarget) -> Option<String> {
        match t {
            AssignTarget::Ident { name, source_line, .. } => {
                let u = up(name);
                if self.is_local(name) {
                    Some(Self::local(name))
                } else if matches!(self.globals.get(&u), Some(Global::Scalar)) {
                    Some(format!("G_{u}"))
                } else {
                    self.err(*source_line, format!("cannot assign to `{name}`"));
                    None
                }
            }
            AssignTarget::Index { target, index, .. } => {
                let i = self.expr(index);
                match self.array_access(target, &i) {
                    Ok((lv, false)) => Some(lv),
                    Ok((_, true)) => {
                        self.errors.push("a table of strings is constant".into());
                        None
                    }
                    Err(m) => {
                        self.errors.push(m);
                        None
                    }
                }
            }
            AssignTarget::FieldAccess { field, source_line, .. } => {
                self.err(*source_line, format!("field access `.{field}` was not lowered"));
                None
            }
        }
    }

    /// A loop variable: a local, or a global scalar of the module. (Names are
    /// case-insensitive: `for k in ...` next to `const K = [...]` would be the table.)
    fn loop_var(&mut self, var: &str, line: usize) -> String {
        if self.is_local(var) {
            return Self::local(var);
        }
        let u = up(var);
        match self.globals.get(&u) {
            Some(Global::Scalar) => format!("G_{u}"),
            Some(_) => {
                self.err(line, format!(
                    "loop variable `{var}` is the array of the same name (names are case-insensitive): rename one of them"
                ));
                "_bad".into()
            }
            None if self.consts.contains_key(&u) => {
                self.err(line, format!(
                    "loop variable `{var}` is the constant of the same name (names are case-insensitive): rename one of them"
                ));
                "_bad".into()
            }
            None => format!("G_{u}"),
        }
    }

    fn stmt(&mut self, s: &Stmt, out: &mut String, ind: usize) {
        // its .vpy line, for gdb (arm/debug_lines.rs)
        out.push_str(&crate::arm::debug_lines::c_line(s.source_line()));
        let pad = "    ".repeat(ind);
        match s {
            Stmt::Assign { target, value, .. } => {
                let v = self.expr(value);
                if let Some(lv) = self.assign_target(target) {
                    let _ = writeln!(out, "{pad}{lv} = {v};");
                }
            }
            Stmt::Let { name, value, .. } => {
                let v = self.expr(value);
                let lv = if self.is_local(name) { Self::local(name) } else { format!("G_{}", up(name)) };
                let _ = writeln!(out, "{pad}{lv} = {v};");
            }
            Stmt::CompoundAssign { target, op, value, .. } => {
                let v = self.expr(value);
                if let Some(lv) = self.assign_target(target) {
                    // the element's address once: its index may have side effects
                    if matches!(target, AssignTarget::Index { .. }) {
                        self.tmp += 1;
                        let p = format!("_p{}", self.tmp);
                        let _ = writeln!(out, "{pad}{{ __typeof__({lv}) *{p} = &{lv}; *{p} = {}; }}", binop(*op, &format!("(int32_t)*{p}"), &v));
                    } else {
                        let _ = writeln!(out, "{pad}{lv} = {};", binop(*op, &lv, &v));
                    }
                }
            }
            Stmt::Expr(e, _) => {
                if let Expr::Call(info) = e {
                    if up(&info.name) == "MSG_DEF" {
                        return;
                    }
                }
                let v = self.expr(e);
                let _ = writeln!(out, "{pad}(void)({v});");
            }
            Stmt::If { cond, body, elifs, else_body, .. } => {
                let c = self.expr(cond);
                let _ = writeln!(out, "{pad}if ({c}) {{");
                self.block(body, out, ind + 1);
                for (ec, eb) in elifs {
                    let c = self.expr(ec);
                    let _ = writeln!(out, "{pad}}} else if ({c}) {{");
                    self.block(eb, out, ind + 1);
                }
                if let Some(eb) = else_body {
                    let _ = writeln!(out, "{pad}}} else {{");
                    self.block(eb, out, ind + 1);
                }
                let _ = writeln!(out, "{pad}}}");
            }
            Stmt::While { cond, body, .. } => {
                let c = self.expr(cond);
                let _ = writeln!(out, "{pad}while ({c}) {{");
                self.block(body, out, ind + 1);
                let _ = writeln!(out, "{pad}}}");
            }
            Stmt::For { var, start, end, step, body, source_line } => {
                let v = self.loop_var(var, *source_line);
                let (a, b) = (self.expr(start), self.expr(end));
                let st = match step {
                    Some(Expr::Number(n)) => *n,
                    _ => 1,
                };
                let _ = writeln!(out, "{pad}for ({v} = {a}; {v} < {b}; {v} += {st}) {{");
                self.block(body, out, ind + 1);
                let _ = writeln!(out, "{pad}}}");
            }
            Stmt::ForIn { var, iterable, body, source_line } => {
                let v = self.loop_var(var, *source_line);
                let len = match iterable {
                    Expr::Ident(id) => match self.globals.get(&up(&id.name)) {
                        Some(Global::Array { len, .. }) | Some(Global::Strings { len }) => *len,
                        _ => 0,
                    },
                    _ => 0,
                };
                self.tmp += 1;
                let i = format!("_i{}", self.tmp);
                match self.array_access(iterable, &i) {
                    Ok((lv, strings)) => {
                        let _ = writeln!(out, "{pad}for (int32_t {i} = 0; {i} < {len}; {i}++) {{");
                        if strings {
                            let _ = writeln!(out, "{pad}    {v} = (int32_t)(intptr_t){lv};");
                        } else {
                            let _ = writeln!(out, "{pad}    {v} = (int32_t){lv};");
                        }
                        self.block(body, out, ind + 1);
                        let _ = writeln!(out, "{pad}}}");
                    }
                    Err(m) => self.err(*source_line, m),
                }
            }
            Stmt::Switch { expr, cases, default, .. } => {
                let v = self.expr(expr);
                self.tmp += 1;
                let t = format!("_s{}", self.tmp);
                let _ = writeln!(out, "{pad}{{ int32_t {t} = {v};");
                let mut first = true;
                for (ce, cb) in cases {
                    let c = self.expr(ce);
                    let kw = if first { "if" } else { "} else if" };
                    first = false;
                    let _ = writeln!(out, "{pad}{kw} ({t} == {c}) {{");
                    self.block(cb, out, ind + 1);
                }
                if let Some(db) = default {
                    if first {
                        let _ = writeln!(out, "{pad}{{");
                    } else {
                        let _ = writeln!(out, "{pad}}} else {{");
                    }
                    self.block(db, out, ind + 1);
                    let _ = writeln!(out, "{pad}}}");
                } else if !first {
                    let _ = writeln!(out, "{pad}}}");
                }
                let _ = writeln!(out, "{pad}}}");
            }
            Stmt::Return(Some(e), _) => {
                let v = self.expr(e);
                let _ = writeln!(out, "{pad}return {v};");
            }
            Stmt::Return(None, _) => {
                let _ = writeln!(out, "{pad}return 0;");
            }
            Stmt::Break { .. } => {
                let _ = writeln!(out, "{pad}break;");
            }
            Stmt::Continue { .. } => {
                let _ = writeln!(out, "{pad}continue;");
            }
            Stmt::Pass { .. } => {}
        }
    }

    // ---- constant values of globals ----------------------------------------------

    fn const_value(&self, e: &Expr) -> Option<i64> {
        const_eval(e, &self.consts)
    }
}

/// A constant expression's value with 32-bit wrapping arithmetic (the ARM targets'
/// integers), or None.
fn const_eval(e: &Expr, consts: &HashMap<String, i64>) -> Option<i64> {
        Some(match e {
            Expr::Number(n) => *n as i64,
            Expr::Ident(id) => *consts.get(&up(&id.name))?,
            Expr::Binary { op, left, right } => {
                let (a, b) = (const_eval(left, consts)? as i32, const_eval(right, consts)? as i32);
                (match op {
                    BinOp::Add => a.wrapping_add(b),
                    BinOp::Sub => a.wrapping_sub(b),
                    BinOp::Mul => a.wrapping_mul(b),
                    BinOp::Div | BinOp::FloorDiv => {
                        if b == 0 {
                            0
                        } else {
                            a.wrapping_div(b)
                        }
                    }
                    BinOp::Mod => {
                        if b == 0 {
                            a
                        } else {
                            a.wrapping_rem(b)
                        }
                    }
                    BinOp::Shl => a.wrapping_shl(b as u32),
                    BinOp::Shr => a.wrapping_shr(b as u32),
                    BinOp::BitAnd => a & b,
                    BinOp::BitOr => a | b,
                    BinOp::BitXor => a ^ b,
                }) as i64
            }
            Expr::BitNot(x) => !(const_eval(x, consts)? as i32) as i64,
            // a mesh's slot (`MESH("name")`): fixed for the compile, so a constant table may
            // hold it (a .vskel's T_MESHES)
            Expr::Call(info) if info.name.eq_ignore_ascii_case("MESH") => match crate::arm::three_d::lower_call(info)? {
                Ok(Lowered::Slot(n)) => n,
                _ => return None,
            },
            _ => return None,
        })
}

/// Every scalar `const`, folded (in any order: a const may use one declared later).
fn fold_consts32(module: &Module) -> Result<HashMap<String, i64>, String> {
    let scalars: Vec<(&String, &Expr, usize)> = module
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Const { value: Expr::List(_), .. } => None,
            Item::Const { name, value, source_line, .. } => Some((name, value, *source_line)),
            _ => None,
        })
        .collect();
    let mut values = HashMap::new();
    loop {
        let mut progress = false;
        for (name, value, _) in &scalars {
            let key = up(name);
            if values.contains_key(&key) {
                continue;
            }
            if let Some(v) = const_eval(value, &values) {
                values.insert(key, v);
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }
    let missing: Vec<String> = scalars
        .iter()
        .filter(|(n, _, _)| !values.contains_key(&up(n)))
        .map(|(n, _, line)| format!("line {line}: const `{n}` is not a constant expression"))
        .collect();
    if missing.is_empty() { Ok(values) } else { Err(missing.join("\n")) }
}

fn binop(op: BinOp, l: &str, r: &str) -> String {
    match op {
        BinOp::Add => format!("({l} + {r})"),
        BinOp::Sub => format!("({l} - {r})"),
        BinOp::Mul => format!("({l} * {r})"),
        BinOp::Div | BinOp::FloorDiv => format!("({l} / {r})"),
        BinOp::Mod => format!("({l} % {r})"),
        BinOp::Shl => format!("((int32_t)((uint32_t)({l}) << ({r})))"),
        BinOp::Shr => format!("({l} >> {r})"),
        BinOp::BitAnd => format!("({l} & {r})"),
        BinOp::BitOr => format!("({l} | {r})"),
        BinOp::BitXor => format!("({l} ^ {r})"),
    }
}

/// The unified `module` as one C file for the uvm2 build.
pub fn generate_c(module: &Module, assets: &[AssetInfo]) -> Result<GeneratedC, String> {
    crate::known_functions::register(module);
    crate::arm::three_d::setup(module);
    let consts = fold_consts32(module)?;
    crate::arm::arrays::setup_narrowing(module, Some(&|e: &Expr| const_eval(e, &consts)))?;
    let frames = crate::m6809::frames::function_scopes(module)?;

    let mut g = Gen {
        assets,
        consts,
        globals: HashMap::new(),
        functions: HashMap::new(),
        aos: HashMap::new(),
        frames,
        cur_slots: BTreeSet::new(),
        vecs: BTreeSet::new(),
        sfx: BTreeSet::new(),
        music: BTreeSet::new(),
        mesh_data: BTreeSet::new(),
        scenes: BTreeSet::new(),
        levels: BTreeSet::new(),
        enemy_levels: BTreeSet::new(),
        anims: BTreeSet::new(),
        instrs: BTreeSet::new(),
        recs: BTreeSet::new(),
        externs: BTreeMap::new(),
        tmp: 0,
        errors: Vec::new(),
    };

    for item in &module.items {
        match item {
            Item::Function(f) => {
                g.functions.insert(up(&f.name), f.params.len());
            }
            Item::GlobalLet { name, value, .. } | Item::Const { name, value, .. } => {
                let u = up(name);
                let kind = match value {
                    Expr::List(v) if !v.is_empty() && v.iter().all(|e| matches!(e, Expr::StringLit(_))) => {
                        Global::Strings { len: v.len() }
                    }
                    Expr::List(v) => Global::Array { elem: crate::arm::arrays::of_global(name), len: v.len() },
                    _ if matches!(item, Item::Const { .. }) => continue, // folded
                    _ => Global::Scalar,
                };
                g.globals.insert(u, kind);
            }
            _ => {}
        }
    }

    // A struct's fields were lowered to one array each (`tie[i].x` -> `TIE__X[i]`): every field
    // then needs its own base address. Put them back as one array of C structs -- one base,
    // fixed offsets, as the C game has them -- when no field array is used as a whole.
    let mut groups: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    {
        let (mut whole, mut indexed) = (HashMap::<String, usize>::new(), HashMap::<String, usize>::new());
        struct Uses<'u> {
            whole: &'u mut HashMap<String, usize>,
            indexed: &'u mut HashMap<String, usize>,
        }
        impl<'a, 'u> crate::m6809::ast_walk::Visitor<'a> for Uses<'u> {
            fn stmt(&mut self, s: &'a Stmt) {
                let t = match s {
                    Stmt::Assign { target: AssignTarget::Index { target, .. }, .. }
                    | Stmt::CompoundAssign { target: AssignTarget::Index { target, .. }, .. } => Some(&**target),
                    Stmt::ForIn { iterable, .. } => Some(iterable),
                    _ => None,
                };
                if let Some(Expr::Ident(id)) = t {
                    *self.indexed.entry(up(&id.name)).or_default() += 1;
                }
            }
            fn expr(&mut self, e: &'a Expr) {
                match e {
                    Expr::Ident(id) => *self.whole.entry(up(&id.name)).or_default() += 1,
                    Expr::Index { target, .. } => {
                        if let Expr::Ident(id) = &**target {
                            *self.indexed.entry(up(&id.name)).or_default() += 1;
                        }
                    }
                    Expr::Call(c) if c.name.eq_ignore_ascii_case("len") => {
                        if let Some(Expr::Ident(id)) = c.args.first() {
                            *self.indexed.entry(up(&id.name)).or_default() += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut v = Uses { whole: &mut whole, indexed: &mut indexed };
        crate::m6809::ast_walk::walk_code(module, &mut v);
        crate::m6809::ast_walk::walk_global_inits(module, &mut v);
        let mut by_base: BTreeMap<String, Vec<(String, String, usize)>> = BTreeMap::new();
        for item in &module.items {
            let Item::GlobalLet { name, .. } = item else { continue };
            let u = up(name);
            let Some(Global::Array { len, .. }) = g.globals.get(&u) else { continue };
            let Some((base, field)) = u.rsplit_once("__") else { continue };
            if base.is_empty() || field.is_empty() || g.globals.contains_key(base) {
                continue;
            }
            by_base.entry(base.to_string()).or_default().push((u.clone(), field.to_lowercase(), *len));
        }
        for (base, fields) in by_base {
            let same_len = fields.iter().all(|f| f.2 == fields[0].2);
            let only_indexed = fields.iter().all(|f| whole.get(&f.0).copied().unwrap_or(0) <= indexed.get(&f.0).copied().unwrap_or(0));
            let distinct: BTreeSet<&String> = fields.iter().map(|f| &f.0).collect();
            if fields.len() < 2 || !same_len || !only_indexed || distinct.len() != fields.len() {
                continue;
            }
            for (u, member, _) in &fields {
                g.aos.insert(u.clone(), (base.clone(), format!("f_{member}")));
            }
            groups.insert(base, fields.into_iter().map(|(u, m, _)| (u, format!("f_{m}"))).collect());
        }
    }
    let mut emitted_groups = BTreeSet::new();

    // ---- data: globals and constant tables ---------------------------------------
    let mut data = String::new();
    let mut init = String::new(); // values not known at compile time, set before main()
    let mut declared = BTreeSet::new();
    for item in &module.items {
        let (name, value, constant) = match item {
            Item::GlobalLet { name, value, .. } => (name, value, false),
            Item::Const { name, value: value @ Expr::List(_), .. } => (name, value, true),
            _ => continue,
        };
        let u = up(name);
        // declared again: still one variable, the first declaration's (as on ARM)
        if !declared.insert(u.clone()) {
            continue;
        }
        let cq = if constant { "const " } else { "" };
        if let Some((base, _)) = g.aos.get(&u).cloned() {
            // the whole struct array, at its first field
            if emitted_groups.insert(base.clone()) {
                let fields = &groups[&base];
                let mut members = String::new();
                let mut rows: Vec<Vec<String>> = Vec::new();
                let mut n = 0;
                for (fu, member) in fields {
                    let Some(Global::Array { elem, len }) = g.globals.get(fu).cloned() else { continue };
                    n = len;
                    let _ = write!(members, " {} {member};", c_type(elem));
                    let vals = module.items.iter().find_map(|it| match it {
                        Item::GlobalLet { name, value: Expr::List(v), .. } if up(name) == *fu => Some(v.clone()),
                        _ => None,
                    }).unwrap_or_default();
                    for (i, e) in vals.iter().enumerate() {
                        let cv = g.const_value(e);
                        if rows.len() <= i {
                            rows.push(Vec::new());
                        }
                        rows[i].push(cv.unwrap_or(0).to_string());
                        if cv.is_none() {
                            let x = g.expr(e);
                            let _ = writeln!(init, "    G_{base}[{i}].{member} = {x};");
                        }
                    }
                }
                if rows.iter().flatten().all(|v| v == "0") {
                    let _ = writeln!(data, "static struct {{{members} }} G_{base}[{n}];");
                } else {
                    let list: Vec<String> = rows.iter().map(|r| format!("{{ {} }}", r.join(", "))).collect();
                    let _ = writeln!(data, "static struct {{{members} }} G_{base}[{n}] = {{ {} }};", list.join(", "));
                }
            }
            continue;
        }
        match (g.globals.get(&u).cloned(), value) {
            (Some(Global::Strings { len }), Expr::List(v)) => {
                let items: Vec<String> = v
                    .iter()
                    .map(|e| if let Expr::StringLit(s) = e { c_string(s) } else { "0".into() })
                    .collect();
                let _ = writeln!(data, "static const char *const G_{u}[{len}] = {{ {} }};", items.join(", "));
            }
            (Some(Global::Array { elem, len }), Expr::List(v)) => {
                let ty = c_type(elem);
                let vals: Vec<Option<i64>> = v.iter().map(|e| g.const_value(e)).collect();
                if vals.iter().all(|x| x == &Some(0)) {
                    let _ = writeln!(data, "static {cq}{ty} G_{u}[{len}];");
                } else {
                    let list: Vec<String> = vals.iter().map(|x| x.unwrap_or(0).to_string()).collect();
                    let _ = writeln!(data, "static {cq}{ty} G_{u}[{len}] = {{ {} }};", list.join(", "));
                }
                for (i, (e, val)) in v.iter().zip(&vals).enumerate() {
                    if val.is_none() {
                        if constant {
                            g.errors.push(format!("constant `{name}`: element {i} is not a constant"));
                        } else {
                            let x = g.expr(e);
                            let _ = writeln!(init, "    G_{u}[{i}] = {x};");
                        }
                    }
                }
            }
            (Some(Global::Scalar), e) => match g.const_value(e) {
                Some(v) => {
                    let _ = writeln!(data, "static int32_t G_{u} = {};", v as i32);
                }
                None => {
                    let _ = writeln!(data, "static int32_t G_{u};");
                    let x = g.expr(e);
                    let _ = writeln!(init, "    G_{u} = {x};");
                }
            },
            _ => {}
        }
    }

    // ---- functions -----------------------------------------------------------------
    let mut protos = String::new();
    let mut bodies = String::new();
    for item in &module.items {
        let Item::Function(f) = item else { continue };
        let u = up(&f.name);
        let label = vpy_parser::symbols::m6809_label(&f.name);
        let frame = g.frames.get(&label).cloned();
        g.cur_slots = frame
            .as_ref()
            .map(|fr| fr.slots.iter().map(|s| up(&s.name)).collect())
            .unwrap_or_default();
        for p in &f.params {
            g.cur_slots.insert(up(p));
        }
        crate::arm::arrays::enter_function(&f.name, &f.params);
        let params: Vec<String> = f.params.iter().map(|p| format!("int32_t {}", Gen::local(p))).collect();
        let sig = format!(
            "static int32_t F_{u}({})",
            if params.is_empty() { "void".to_string() } else { params.join(", ") }
        );
        let _ = writeln!(protos, "{sig};");
        let _ = writeln!(bodies, "{sig}\n{{");
        let param_set: BTreeSet<String> = f.params.iter().map(|p| up(p)).collect();
        let locals: Vec<String> = g
            .cur_slots
            .iter()
            .filter(|s| !param_set.contains(*s))
            .map(|s| format!("{} = 0", Gen::local(s)))
            .collect();
        if !locals.is_empty() {
            let _ = writeln!(bodies, "    int32_t {};", locals.join(", "));
        }
        let mut body = String::new();
        let start = g.errors.len();
        crate::arm::debug_lines::enter_c(&f.name);
        g.block(&f.body, &mut body, 1);
        body.push_str(&crate::arm::debug_lines::c_leave());
        crate::origins::locate_new(&mut g.errors, start, &f.name);
        bodies.push_str(&body);
        bodies.push_str("    return 0;\n}\n\n");
    }
    crate::arm::arrays::enter_function("", &[]);

    if !g.functions.contains_key("MAIN") && !g.functions.contains_key("LOOP") {
        g.errors.push("the program has neither main() nor loop()".into());
    }
    if !g.errors.is_empty() {
        let mut seen = BTreeSet::new();
        let errs: Vec<String> = g.errors.into_iter().filter(|e| seen.insert(e.clone())).collect();
        return Err(errs.join("\n"));
    }

    // ---- assets: the images libvpy and vpy3d read (as `vpy_cli compile-asset --format c`) ----
    let path_of = |t: AssetType, n: &str| {
        assets.iter().find(|a| a.asset_type == t && a.name == n).map(|a| std::path::PathBuf::from(&a.path))
    };
    let mut asset_c = String::new();
    let mut mesh_names: BTreeSet<String> = g.mesh_data.clone();
    let mut scene_tables = String::new();
    for name in &g.scenes {
        let path = path_of(AssetType::Scene, name).ok_or_else(|| format!("scene \"{name}\" not found"))?;
        let c = crate::vsceneres::compile_vscene_file_to_bytes(&path).map_err(|e| format!("scene \"{name}\": {e}"))?;
        asset_c.push_str(&bytes_c(&format!("{}_vscene", asset_sym(name)), &c.bytes));
        let list: Vec<String> = c.meshes.iter().map(|m| format!("{}_vmesh", asset_sym(m))).collect();
        let _ = writeln!(
            scene_tables,
            "static const unsigned char *const {}_vscene_meshes[] = {{ {} }};",
            asset_sym(name),
            list.join(", ")
        );
        mesh_names.extend(c.meshes.iter().cloned());
    }
    for name in &mesh_names {
        let path = path_of(AssetType::Mesh, name).ok_or_else(|| format!("mesh \"{name}\" not found"))?;
        let b = crate::vmeshres::compile_vmesh_file_to_bytes(&path).map_err(|e| format!("mesh \"{name}\": {e}"))?;
        asset_c.push_str(&bytes_c(&format!("{}_vmesh", asset_sym(name)), &b));
    }
    asset_c.push_str(&scene_tables);
    // Levels, enemies and animations draw .vec arrays through a table of pointers: their sprite
    // names join the .vec set, and the tables go after the arrays they point at.
    let mut vec_names: BTreeSet<String> = g.vecs.clone();
    let mut tables = String::new();
    let vec_of = |sym_or_name: &str| -> Option<String> {
        // a sprite named by its asset name, or by the assembly symbol `_{NAME}_VEC`
        assets
            .iter()
            .filter(|a| a.asset_type == AssetType::Vector)
            .find(|a| a.name == sym_or_name || format!("_{}_VEC", asset_sym(&a.name)) == sym_or_name)
            .map(|a| a.name.clone())
    };
    for name in &g.levels {
        let path = path_of(AssetType::Level, name).ok_or_else(|| format!("level \"{name}\" not found"))?;
        let (b, sprites) =
            crate::levelres::compile_vplay_file_to_c_bytes(&path).map_err(|e| format!("level \"{name}\": {e}"))?;
        asset_c.push_str(&bytes_c(&format!("{}_level", asset_sym(name)), &b));
        let mut list = Vec::new();
        for sp in &sprites {
            let v = vec_of(sp).ok_or_else(|| format!("level \"{name}\": sprite \"{sp}\" has no .vec"))?;
            list.push(format!("{}_vec", asset_sym(&v)));
            vec_names.insert(v);
        }
        if list.is_empty() {
            list.push("0".into());
        }
        let _ = writeln!(tables, "static const unsigned char *const {}_level_sprites[] = {{ {} }};", asset_sym(name), list.join(", "));
    }
    for name in &g.enemy_levels {
        let path = path_of(AssetType::Level, name).ok_or_else(|| format!("level \"{name}\" not found"))?;
        let (b, syms, blobs) =
            crate::levelres::compile_enemies_to_c_bytes(&path).map_err(|e| format!("enemies of \"{name}\": {e}"))?;
        asset_c.push_str(&bytes_c(&format!("{}_enemies", asset_sym(name)), &b));
        let blob_c = |sym: &str| format!("ex_{}", sym.trim_start_matches('_').to_lowercase());
        for (sym, bytes) in &blobs {
            asset_c.push_str(&bytes_c(&blob_c(sym), bytes));
        }
        let mut list = Vec::new();
        for sym in &syms {
            if let Some(v) = vec_of(sym) {
                list.push(format!("{}_vec", asset_sym(&v)));
                vec_names.insert(v);
            } else if blobs.iter().any(|(s, _)| s == sym) {
                list.push(blob_c(sym));
            } else {
                return Err(format!("enemies of \"{name}\": sprite {sym} is neither a .vec nor a blob"));
            }
        }
        if list.is_empty() {
            list.push("0".into());
        }
        let _ = writeln!(tables, "static const unsigned char *const {}_enemy_sprites[] = {{ {} }};", asset_sym(name), list.join(", "));
    }
    for name in &g.anims {
        let path = path_of(AssetType::Animation, name).ok_or_else(|| format!("animation \"{name}\" not found"))?;
        let res = crate::animres::VanimResource::load(&path).map_err(|e| format!("animation \"{name}\": {e}"))?;
        let (b, sprites) = res.compile_to_c_bytes().map_err(|e| format!("animation \"{name}\": {e}"))?;
        asset_c.push_str(&bytes_c(&format!("{}_anim", asset_sym(name)), &b));
        let mut list = Vec::new();
        for sp in &sprites {
            let v = vec_of(sp).ok_or_else(|| format!("animation \"{name}\": frame \"{sp}\" has no .vec"))?;
            list.push(format!("{}_vec", asset_sym(&v)));
            vec_names.insert(v);
        }
        if list.is_empty() {
            list.push("0".into());
        }
        let _ = writeln!(tables, "static const unsigned char *const {}_anim_sprites[] = {{ {} }};", asset_sym(name), list.join(", "));
        let _ = writeln!(tables, "static VpycAnim {}_anim_state;", asset_sym(name));
    }
    for name in &g.instrs {
        let path = path_of(AssetType::Instrument, name).ok_or_else(|| format!("instrument \"{name}\" not found"))?;
        let r = crate::instrres::InstrResource::load(&path).map_err(|e| format!("instrument \"{name}\": {e}"))?;
        asset_c.push_str(&bytes_c(&format!("{}_instr", asset_sym(name)), &r.compile_to_bytes()));
    }
    let (card_dir, card_recs) = card_recordings(module)?;
    let mut card_files = Vec::new();
    if !card_recs.is_empty() {
        asset_c.push_str("const unsigned char *vpyj_rec(const char *name);   /* vpy_jukebox.c: a recording loaded off the card, 0 until it is in */\n");
    }
    for name in g.recs.iter().chain(card_recs.iter()).collect::<BTreeSet<_>>() {
        let path = path_of(AssetType::Recording, name).ok_or_else(|| format!("recording \"{name}\" not found"))?;
        let text = std::fs::read_to_string(&path).map_err(|e| format!("recording \"{name}\": {e}"))?;
        let b = crate::vrec_chain::compile_vrec_json_to_rom_table(&text).map_err(|e| format!("recording \"{name}\": {e}"))?;
        if card_recs.contains(name) {
            let file = format!("{}.VRT", name.to_uppercase());
            let at = if card_dir.is_empty() { file } else { format!("{card_dir}/{file}") };
            let _ = writeln!(asset_c, "#define {}_vrec vpyj_rec(\"{name}\")   /* on the card: {at} ({} bytes) */", asset_sym(name), b.len());
            card_files.push((at, b));
        } else {
            asset_c.push_str(&bytes_c(&format!("{}_vrec", asset_sym(name)), &b));
        }
    }
    for name in &vec_names {
        let path = path_of(AssetType::Vector, name).ok_or_else(|| format!("vector \"{name}\" not found"))?;
        let b = crate::pitrex::assets::compile_vec_file_to_bytes(&path).map_err(|e| format!("vector \"{name}\": {e}"))?;
        asset_c.push_str(&bytes_c(&format!("{}_vec", asset_sym(name)), &b));
    }
    asset_c.push_str(&tables);
    for name in &g.sfx {
        let path = path_of(AssetType::Sfx, name).ok_or_else(|| format!("sound effect \"{name}\" not found"))?;
        let b = crate::pitrex::assets::compile_vsfx_file_to_bytes(&path).map_err(|e| format!("sfx \"{name}\": {e}"))?;
        asset_c.push_str(&bytes_c(&format!("{}_sfx", asset_sym(name)), &b));
    }
    for name in &g.music {
        let path = path_of(AssetType::Music, name).ok_or_else(|| format!("music \"{name}\" not found"))?;
        let b = crate::pitrex::assets::compile_vmus_file_to_bytes(&path).map_err(|e| format!("music \"{name}\": {e}"))?;
        asset_c.push_str(&bytes_c(&format!("{}_music", asset_sym(name)), &b));
    }

    let uses_jukebox = crate::arm::three_d::uses_jukebox(module);
    let mut c = String::new();
    c.push_str("/* Generated by vpy_cli from a VPy program (the C backend for uvm2): do not edit.\n");
    c.push_str(" * Compiled for size and with wrapping integers, like the ARM backend's arithmetic. */\n");
    c.push_str("#pragma GCC optimize (\"Os\", \"wrapv\", \"no-strict-aliasing\")\n");
    c.push_str("#include <stdint.h>\n#include \"vpy.h\"\n\n");
    c.push_str("extern int32_t vpyx_args[12];\n");
    for (f, arity) in &g.externs {
        let args = vec!["int32_t"; *arity].join(", ");
        let ret = if returns_void(f) { "void" } else { "int32_t" };
        let _ = writeln!(c, "extern {ret} {f}({});", if args.is_empty() { "void".to_string() } else { args });
    }
    if uses_jukebox {
        c.push_str("void vpyj_frame(void);\n");
    }
    c.push_str(ANIM_C);
    c.push_str("\n/* ---- assets ---- */\n");
    c.push_str(&asset_c);
    c.push_str("\n/* ---- globals ---- */\n");
    c.push_str(&data);
    c.push_str("\n/* ---- functions ---- */\n");
    c.push_str(&protos);
    c.push('\n');
    c.push_str(&bodies);
    c.push_str("/* ---- the frame: libvpy's vpy_run waits for the beam, reads the buttons and steps\n");
    c.push_str("        the music and effects before every loop() ---- */\n");
    c.push_str("static void vpy_setup(void)\n{\n");
    c.push_str(&init);
    if g.functions.contains_key("MAIN") {
        c.push_str("    F_MAIN();\n");
    }
    c.push_str("}\n\nstatic void vpy_loop(void)\n{\n");
    c.push_str("    vpyc_frame++;      /* DRAW_ANIM: each animation ticks once a frame */\n");
    if uses_jukebox {
        c.push_str("    vpyj_frame();      /* the jukebox: a slice more of the card, the jack topped up */\n");
    }
    if g.functions.contains_key("LOOP") {
        c.push_str("    F_LOOP();\n");
    }
    c.push_str("}\n\nextern void vpyf_install(void);   /* vpy_fault.c: a HardFault that writes its registers and SRAM to the card */\n\nint main(void)\n{\n    vpyf_install();\n    vpy_run(vpy_setup, vpy_loop);\n    return 0;\n}\n");
    Ok(GeneratedC { c_source: c, uses_jukebox, card_files })
}
