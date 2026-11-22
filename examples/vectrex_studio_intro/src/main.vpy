META TITLE = "VECTREX STUDIO"

# ============================================================
#  VECTREX STUDIO — boot intro + game menu
#
#  state 0 INTRO : 3D "VS" logo rotating reveal + fade-in +
#                  VECTREX wordmark + jingle.
#  state 1 MENU  : game launcher. Being built up from MINIMAL
#                  on HW (frame budget + broken VIA reads) —
#                  music / joystick / DRAW_RECORDING previews
#                  are commented out for now, added back one at
#                  a time (see NOTE blocks).
#  Transition: ~5 s in (after the jingle envelope + a couple s).
# ============================================================

state: i16 = 0          # 0 = intro, 1 = menu
music_on: i16 = 0       # jingle-started latch (play once)
fade: i16 = 0           # brightness fade-in level, eases 0 -> FADE_MAX
logo_rot: i16 = 0       # logo Y-rotation angle (0..127 = full turn)
t: i16 = 0              # frame counter
sel: i16 = 0            # menu: selected game index
nav_latch: i16 = 0      # menu: joystick edge latch (one move per push)
jy: i16 = 0             # menu: stick Y this frame, centred on its rest
btn_latch: i16 = 1      # menu: buttons 3/4 act on a press, not while held (1 = wait for release)
not_saved: i16 = 0      # menu: frames left showing "NOT SAVED" after a calibration
cat: i16 = 0            # menu: the carousel's category (a maker, from menu/games.txt)
cat_latch: i16 = 0      # menu: stick left/right edge latch
jx: i16 = 0             # menu: stick X this frame
hint: i16 = 150         # menu: frames left showing the buttons' legend (~3 s)
dbg: i16 = 0            # DIAGNOSTIC, poked over SWD: 1 no preview, 2 no long lines, 4 no header/info text, 8 no list text, 16 three rows, 32 list at size 3

FADE_MAX: i16 = 80     # peak brightness
SPIN_FRAMES: i16 = 128  # spin for 2 full turns (~2.56 s), covers the jingle
MENU_START: i16 = 250   # frame to switch to the menu (~5 s @ 50 fps)


def main():
    pass


def loop():
    t = t + 1

    # kick off the jingle on the first frame (latched so it plays once)
    if music_on == 0:
        music_on = 1
        PLAY_MUSIC("jingle")

    # ============ STATE 0 : INTRO ============
    if state == 0:
        # fade in from black over ~1 s, then hold
        if fade < FADE_MAX:
            fade = fade + 2

        # reveal spin: 2 Y-turns while the jingle plays, settle facing front
        if t < SPIN_FRAMES:
            logo_rot = logo_rot + 2
            if logo_rot >= 128:
                logo_rot = logo_rot - 128
        else:
            logo_rot = 0

        SET_INTENSITY(fade)
        PRINT_TEXT(-25,-50, "STUDIO")

        # "VS" 3D logo (upper centre)
        SET_INTENSITY(fade)
        DRAW_VECTOR_3D("logo", 0, logo_rot, 0, 0, 34)

        # VECTREX wordmark (lower centre)
        SET_INTENSITY(fade)
        DRAW_VECTOR("text", 0, -40)

        

        # after the jingle (+ a couple seconds), go to the menu
        if t >= MENU_START:
            state = 1

    # ============ STATE 1 : MENU ============
    # elif (not a 2nd if): on the transition frame only the intro block runs and
    # sets state=1; the menu starts NEXT frame → no double-draw overrun.
    #
    # THE BUDGET IS LETTERS. A character at size 4 costs ~3.3 lit strokes and the whole frame
    # has ~300 for 50 fps (measured 2026-11-22: 457 strokes = 29.7 ms with Star Wars playing),
    # ~120 of them the preview. So: one category name, five short titles, one line of data,
    # and the buttons' legend only for the first seconds.
    #
    # Layout (Vectrex units, text size 4 = ~7.5 units a character, measured on the tube):
    #   y 108       < ATARI >            the carousel: stick left/right
    #   y  96       ─────────            rule
    #   y 70..-18   five games           x -120..-30, the selected one framed
    #   right       the preview window   centre (56, 20), scale 64 -> 128 x 128
    #   y -60       1983  SHOOTER        the selected game's year and genre
    #   y -100      3 SETUP  4 START     the first ~3 s only
    elif state == 1:
        nc = SD_CAT_COUNT()
        n = SD_FILE_COUNT()
        if n == 0:
            SET_INTENSITY(80)
            SET_TEXT_SIZE(4)
            PRINT_TEXT(-20, 0, "NO SD")
        else:
            # --- the carousel: stick left/right, round the ends ---
            jx = J1_X()
            if jx > 64:
                if cat_latch == 0:
                    cat = cat + 1
                    if cat >= nc:
                        cat = 0
                    n = SD_SET_CAT(cat)
                    sel = 0
                    cat_latch = 1
            elif jx < -64:
                if cat_latch == 0:
                    cat = cat - 1
                    if cat < 0:
                        cat = nc - 1
                    n = SD_SET_CAT(cat)
                    sel = 0
                    cat_latch = 1
            else:
                cat_latch = 0

            # --- the list: stick up/down, one step per push, round the ends ---
            jy = J1_Y()
            if jy > 64:
                if nav_latch == 0:
                    sel = sel - 1
                    if sel < 0:
                        sel = n - 1
                    nav_latch = 1
            elif jy < -64:
                if nav_latch == 0:
                    sel = sel + 1
                    if sel >= n:
                        sel = 0
                    nav_latch = 1
            else:
                nav_latch = 0
            if sel >= n:
                sel = n - 1

            SET_TEXT_SIZE(4)
            # --- header: < MAKER > and the rule ---
            SET_INTENSITY(90)
            if (dbg & 4) == 0:
                if nc > 1:
                    PRINT_TEXT(-124, 108, "<")
                    PRINT_TEXT(112, 108, ">")
                PRINT_TEXT(-96, 108, SD_CAT_NAME(cat))
            if (dbg & 2) == 0:
                DRAW_LINE(-124, 96, 124, 96, 50)

            # --- five rows, scrolling to keep the selection visible ---
            rows = 5
            if (dbg & 16) != 0:
                rows = 3
            if (dbg & 32) != 0:
                SET_TEXT_SIZE(3)
            top = 0
            if n > rows:
                top = sel - rows / 2
                if top < 0:
                    top = 0
                if top > n - rows:
                    top = n - rows
            row = 0
            i = top
            while i < n and row < rows:
                y = 70 - row * 22
                bright = 45
                if i == sel and (dbg & 2) == 0:
                    bright = 100
                    # the selection's frame
                    DRAW_LINE(-124, y + 6, -30, y + 6, 70)
                    DRAW_LINE(-30, y + 6, -30, y - 12, 70)
                    DRAW_LINE(-30, y - 12, -124, y - 12, 70)
                    DRAW_LINE(-124, y - 12, -124, y + 6, 70)
                SET_INTENSITY(bright)
                if (dbg & 8) == 0:
                    PRINT_TEXT(-120, y, SD_FILE_NAME(i))
                i = i + 1
                row = row + 1

            # --- the selected game's data ---
            SET_TEXT_SIZE(4)
            SET_INTENSITY(60)
            if (dbg & 4) == 0:
                PRINT_TEXT(-120, -60, SD_GAME_INFO(sel, 0))
                PRINT_TEXT(-70, -60, SD_GAME_INFO(sel, 1))

            # --- the preview window and its recording (preview/<game>.vrb) ---
            if (dbg & 2) == 0:
                DRAW_LINE(-8, 84, 120, 84, 60)
                DRAW_LINE(120, 84, 120, -44, 60)
                DRAW_LINE(120, -44, -8, -44, 60)
                DRAW_LINE(-8, -44, -8, 84, 60)
            if (dbg & 1) == 0:
                DRAW_SD_PREVIEW(sel, 56, 20, 64)

        # --- buttons, on a PRESS: 3 calibrates, 4 starts the selected game ---
        # Not while held: the calibration screen also closes with button 4, and
        # that same press must not launch a game the moment the menu comes back.
        # LAUNCH_GAME loads <NAME>.BIN and does not return (exit: hold all 4 ~1 s).
        b3 = J1_BUTTON_3()
        b4 = J1_BUTTON_4()
        if b3 == 1 and btn_latch == 0:
            btn_latch = 1
            if CALIBRATE() == 0:
                not_saved = 150
        elif b4 == 1 and btn_latch == 0:
            btn_latch = 1
            if n > 0:
                LAUNCH_GAME(sel)
        elif b3 == 0 and b4 == 0:
            btn_latch = 0

        # --- the buttons' legend, the first ~3 s only (it costs ~50 strokes a frame) ---
        if hint > 0:
            hint = hint - 1
            SET_INTENSITY(50)
            PRINT_TEXT(-60, -100, "3 SETUP  4 START")
        if not_saved > 0:
            not_saved = not_saved - 1
            SET_INTENSITY(80)
            PRINT_TEXT(-34, -122, "NOT SAVED")
