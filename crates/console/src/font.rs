//! The font: one 8 by 16 cell per character, one bit per pixel.

/// Width of a glyph's cell in pixels.
pub const WIDTH: usize = 8;
/// Height of a glyph's cell in pixels.
pub const HEIGHT: usize = 16;

/// Free rows above and free columns left of the drawings in `font.txt`.
const TOP: usize = 2;
const LEFT: usize = 1;
/// Most rows and columns of a drawing: the cell without what stays free (the
/// row at the bottom too, so lines of text never touch).
const DRAWN_ROWS: usize = HEIGHT - TOP - 1;
const DRAWN_COLUMNS: usize = WIDTH - LEFT;

/// The glyph of the space, all background.
pub const BLANK: u8 = 0;
/// The mark for a character the font has not got.
pub const UNKNOWN: u8 = 95;
const COUNT: usize = 96;

/// The rows of every glyph, top first; the leftmost pixel is bit 7.
static GLYPHS: [[u8; HEIGHT]; COUNT] = parse(include_bytes!("font.txt"));

/// The glyph that shows `c`: its own, or [`UNKNOWN`].
pub fn glyph(c: char) -> u8 {
    match c {
        ' '..='~' => c as u8 - b' ',
        _ => UNKNOWN,
    }
}

/// The rows of a glyph; those of [`UNKNOWN`] for a number that is none.
pub fn rows(glyph: u8) -> &'static [u8; HEIGHT] {
    GLYPHS
        .get(usize::from(glyph))
        .unwrap_or(&GLYPHS[UNKNOWN as usize])
}

/// Read `font.txt` (which explains its format). Runs at compile time, so a
/// mistake in the file is a build error.
pub(crate) const fn parse(text: &[u8]) -> [[u8; HEIGHT]; COUNT] {
    let mut glyphs = [[0; HEIGHT]; COUNT];
    // Glyph 0 is the space, which is not in the file.
    let mut glyph = 0;
    let mut row = 0;
    let mut i = 0;
    while i < text.len() {
        let start = i;
        while text[i] != b'\n' {
            i += 1;
        }
        let end = i;
        i += 1;
        if end - start > 2 && text[start] == b'=' && text[start + 1] == b' ' {
            glyph += 1;
            row = 0;
            assert!(
                glyph == UNKNOWN as usize || text[start + 2] == b' ' + glyph as u8,
                "a glyph is out of order"
            );
        } else if glyph > 0 && end > start {
            assert!(row < DRAWN_ROWS, "a glyph has too many rows");
            assert!(end - start <= DRAWN_COLUMNS, "a row has too many pixels");
            let mut x = 0;
            while start + x < end {
                match text[start + x] {
                    b'#' => glyphs[glyph][TOP + row] |= 0x80 >> (LEFT + x),
                    b'.' => {}
                    _ => panic!("a pixel is neither # nor ."),
                }
                x += 1;
            }
            row += 1;
        }
    }
    assert!(glyph == UNKNOWN as usize, "a glyph is missing");
    glyphs
}
