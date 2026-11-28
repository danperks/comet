# Ask: an atom's picture over text of several characters draws once

**Who needs it:** Zeron's composer, Forge's Link previews (ui/ds/forge_link_chips.luau). A bare address in the draft shows as a chip: a globe, then the page's title. The draft's text stays the address, so the chip is an atom over the address whose `style.svg` is the chip drawn (the types say of it: "its text shown as a picture instead (an equation) … one caret unit, its text kept for copy and search").

**What's wrong** (zgx `b8f298b6`, macOS):

1. **The picture is drawn again for each character after the first**, at the picture's right edge, over the text that follows. An atom over one character (or over U+FFFC) draws once. It looks like `inline_box_places` (zgx-text `text.rs`) gives a place for every glyph of the run that carries the box, not only its first, and `pictures_between` draws the picture at each.
2. **A picture of no width reads as its line's end to a click.** With an atom whose picture is `width = 0`, a click past the end of that line puts the caret at the atom's start, not at the line's end. (rich_text.rs's fallback layout says as much of a zero-width cell; the shaped path has the same.)

## The repro

`zgx-run app.luau` (`app.luau` beside this file): three text areas over the same words.

- The first: one atom over the address. The grey chip is drawn, and again to its right, over " now and…".
- The second: the address as two atoms, the chip over its first character and a picture of nothing, a fiftieth of an EM wide, over the rest. As it should look.
- The third: as the second with the rest's picture of no width. It looks the same; click past the end of the line and the caret lands inside the address.

## Wanted

An atom's picture over text drawn once, at its start, however long its text; and a box of no width hit as any other.

## Meanwhile (what the app does)

Each chip is two atoms (ui/ds/forge_link_urls.luau `atoms`): the picture over the address's first character, and a picture of nothing, 0.02 EM wide, over the rest. They are two caret units, so the composer makes them one itself: a caret that lands between them goes on to the chip's other end, and a key that deletes one half deletes the other (`settle`, `orphans`). With this fixed a chip is one atom and both go.
