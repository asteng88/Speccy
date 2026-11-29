# Invasion of the Body Snatchas!

- **Tape File**: `I/Invasion Of The Body Snatchas!.tzx`
- **ZXDB ID**: `2538`
- **Genre**: Arcade Game: Shoot-em-up
- **Machine**: ZX-Spectrum 48K
- **Max Players**: 1
- **Source**: Official Manual/Instructions (ZXDB)

## Keys to Start the Game
- Press 0, 1, SPACE, or ENTER (or S / P) on the title screen to start

## Keys to Play the Game
- AGF/Protek joystick press 'K'.
- N - MOVE UP
- M - MOVE DOWN
- X - MOVE RIGHT
- Z - MOVE LEFT
- A S, D, F or G - FIRE
- If you wish to use the Kempston or Fuller joysticks press *J', any key except
- 1, 2, 3, 4 can then be used for smart bomb.
- - Fuller joystick changed to Kempston joystick
- LD A,2                         ; to mask and jump to Kempston read
- ORG 40656                      ; Kempston joystick read
- IN A,(31)                      ; Read Kempston
