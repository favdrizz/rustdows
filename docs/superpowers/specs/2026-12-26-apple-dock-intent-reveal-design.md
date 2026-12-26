# Apple Dock Intent-Reveal & Instant-Dismiss Design (`topbar`)

## Intent & Why
When an application fills 100% of the monitor (`fill=1, float=0, shelf=0`, e.g. Discord, WhatsApp, chat editors), the user's message input box sits directly along the bottom edge of the screen. Today's Oxid dock reveals with `0 ms` dwell across a wide `~960 px` bottom strip and expands its keep-open hitbox to include invisible upward magnification headroom (`~88 px`), causing accidental pop-ups that cover the chat input box and stay stuck over it while clicking or typing.

## Approaches Considered
1. **Approach 1 — Real macOS Intent-Reveal + Instant Dismiss *(Chosen)*:** Keep 100% full-screen zero-gap bottom dock, add an intentional bottom-center dwell gate (`220 ms`), narrow the trigger strip (`300 px` × `2 px`), tighten the visible keep-open hitbox to the actual dock body, and instantly dismiss on typing or outside clicks.
   - *Trade-off:* Deliberately revealing the dock requires resting at the bottom-center edge for `~0.22 s` (matching native macOS Dock).
2. **Approach 2 — iPadOS Home-Bar Indicator Strip:** Same rules plus a permanent ~2 px translucent bottom-center pill.
   - *Trade-off:* Adds a permanent visual element over apps.
3. **Approach 3 — Move Dock to Top/Side or Hotkey-Only:** Avoids bottom UI entirely.
   - *Trade-off:* Sacrifices the classic Apple bottom dock layout.

## Goals / Non-Goals / Anti-Goals
- **Goals:** Zero accidental dock pop-ups when clicking or hovering bottom chat inputs; immediate dismissal when typing or clicking outside the dock; smooth Apple reveal when deliberately resting at the bottom-center edge.
- **Non-Goals:** Changing empty-desktop dock visibility (stays visible on desktop when global auto-hide is off); adding new hooks or UI chrome; modifying non-Oxid taskbar styles (`win7`, `win11`).
- **Anti-Goals:** Never break drag-and-drop or text selection near the bottom edge (trigger suppressed while left mouse button is held); never trap keyboard input in games or flyouts; stay 100% Vanguard/anti-cheat safe (reuses existing `topbar` keyboard hook with a lock-free atomic flag).

## Behavior Specification
1. **Hidden Reveal Gate (`bar_p <= 0.01`):**
   - Trigger zone: bottom `2 px` scaled (`y >= mb - sc(2)`), centered `300 px` wide (`|x - cx| <= sc(150)`).
   - Dwell threshold: cursor must remain continuously inside the trigger zone for **`220 ms`** with left mouse button released (`!lbtn_down`) and outside any post-dismiss cooldown.
   - Leaving the strip before `220 ms` immediately resets the dwell timer.
2. **Visible Keep-Open Area (`bar_p > 0.01`):**
   - Bounded to the actual dock body (`top = mb - dock_h - sc(4)`, horizontal pad `sc(12)`) rather than adding full invisible `headroom`, plus exact `mac::headroom_hit()` only when hovering an actively magnified icon.
   - Leave hide delay over covered apps (`mac_cov`) tightened from `320 ms` to **`180 ms`**.
3. **Instant Dismiss & Cooldown:**
   - **Typing dismiss:** Any non-modifier key down in `run.rs`'s keyboard hook (when `!fly::any_open() && !taskview::is_open()`) sets an atomic dismiss flag → immediately hides the dock (`0 ms` delay) and starts a **`650 ms`** re-trigger cooldown.
   - **Outside click dismiss:** Pressing left mouse button while outside the dock body (when visible and `!fly::any_open()`) immediately hides the dock (`0 ms` delay) and starts a **`450 ms`** re-trigger cooldown.
4. **Shared State Machine & Tests:**
   - Centralize all reveal/dwell/keep-open/dismiss logic in a pure, deterministic `DockRevealGate` struct inside `plugins/topbar/src/anim.rs`, consumed by both `edge_watch()` and `fs_update()`, with unit tests covering overshoot rejection, `220 ms` intentional dwell, drag suppression, tight hitbox, typing dismiss + cooldown, and outside-click dismiss.
