//! Syntax lexer generated from `vendor/highlights/highlights.wasm`.
//! See `docs/development.md` for the command to regenerate it.

#[allow(clippy::all, dead_code, reason = "Generated from the bundled Highlights module")]
#[rustfmt::skip]
#[path = "../../../vendor/highlights/highlights.rs"]
mod generated;

pub use generated::Wasm2RsTrap;

pub struct Lexer(generated::Instance<Unicode>);

impl Default for Lexer {
    fn default() -> Self {
        Self(generated::Instance::new(Unicode))
    }
}

impl Lexer {
    pub fn memory(&mut self) -> &mut Vec<u8> {
        self.0.memory()
    }

    pub fn highlight(&mut self) {
        self.0.highlight();
    }
}

struct Unicode;

impl generated::Imports for Unicode {
    fn env_is_id_start(
        &mut self,
        lexer: &mut generated::Instance<Self>,
        ptr: i32,
        len: i32,
    ) -> i32 {
        id_class(lexer.memory(), ptr, len, true)
    }

    fn env_is_id_continue(
        &mut self,
        lexer: &mut generated::Instance<Self>,
        ptr: i32,
        len: i32,
    ) -> i32 {
        id_class(lexer.memory(), ptr, len, false)
    }
}

fn id_class(memory: &[u8], ptr: i32, len: i32, start: bool) -> i32 {
    if ptr < 0 || !(1..=4).contains(&len) {
        return 0;
    }
    let Some(ch) = memory
        .get(ptr as usize..ptr as usize + len as usize)
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|text| text.chars().next())
    else {
        return 0;
    };
    let yes = if start {
        unicode_ident::is_xid_start(ch)
    } else {
        matches!(ch, '\u{200c}' | '\u{200d}') || unicode_ident::is_xid_continue(ch)
    };
    i32::from(yes)
}
