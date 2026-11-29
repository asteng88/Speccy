# Scope II

- **Tape File**: `S/Scope II - Side A.tzx`
- **ZXDB ID**: `8660`
- **Genre**: Programming: General
- **Machine**: ZX-Spectrum 48K
- **Max Players**: 1
- **Source**: Official Manual/Instructions (ZXDB)

## Keys to Start the Game
- 180 REM put;196,21,1,PRESS ENTER TO START THE GAME
- 1750 REM put;240,15,3,PRESS ENTER TO PLAY AGAIN!
- Press 0, 1, SPACE, or ENTER (or S / P) on the title screen to start

## Keys to Play the Game
- 1)  Spelling a key-word with a capital letter to begin.
- program uses up. This will be the number printed to the screen if no
- draw; colour, + or - left or right, + or - up or down.
- whether the line is to be drawn to the right + or the left -, and secondly
- draw up + or down - and by how many pixels. Notice that the direction
- pixels across the screen, and 176 down.
- of 32 positions across the screen, by 22 down.
- We also require a routine which will detect a key press.
- the pront position one place to the right.
- the value 32 which is the first "off screen" value to the right.
- is found that the user is pressing a key in the range "0" to "9" or
- get       v            Causes a key scan to take place and the result to
- screen up.
- 870 REM put;57,14,1,USE KEYS A,B,C,D,E,F,G TO PLAY
- 160 REM put;71,11,0,Move left with key 5 and right with key 8.
- Fire your laser with key 7.
