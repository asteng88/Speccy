# Laser Basic

- **Tape File**: `L/Laser Basic - Tape 2 - Side A.tzx`
- **ZXDB ID**: `8327`
- **Genre**: Programming: BASIC
- **Machine**: ZX-Spectrum 48K
- **Max Players**: 1
- **Source**: Official Manual/Instructions (ZXDB)

## Keys to Start the Game
- Press 0, 1, SPACE, or ENTER (or S / P) on the title screen to start

## Keys to Play the Game
- BASIC, the key REM being produced by pressing the E key. Now type in the
- Of course there is no keyword .COL= so you have to type. (symbol shift M)
- before it executes and the interpreter waits until you press a key to
- execute the line, or CAPS SHIFT BREAK to exit with the option to re-execute
- ROW is set to 0 (top row), and COL is set to -4
- Note the FN part of .PROCFN in line 40 is the keyword FN (symbol shift 2).
- SPN	Number of the sprite to be set up.  (1-255)
- e.g.	.NPX=-1 is one pixel down.
- .NPX=1 is one pixel up.
- scroll up and a 1 pixel scroll down.
- Line 40	produces 300 1 pixel scrolls up.
- Line 60	produces 300 1 pixel scrolls down.
- a series of nested FOR-NEXT loops the top row of attributes is scrolled by 1
- character, the second row is scrolled by 2 characters etc. As this sequence
- pixel data that is left.
- ROW	Top row of target screen position		(0-23)
- 70.COL=X:.PTXR: PAUSE 4:.PTXR
- ROW	Top row of target screen window		(0-23)
- SRW	Top row of sprite window		(0 to sprite height -1)
- SRW	Top row of sprite window		(1 - SPRITE HEIGHT)
