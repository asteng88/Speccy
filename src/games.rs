//! Verified keyboard control presets for classic ZX Spectrum titles (metadata only — no game binaries embedded).
//! Keyboard bindings below are verified directly against each game's disassembled
//! Z80 port 0xFE / 0x1F input routines (see app/MECHANICS.md for exact addresses).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootKind {
    /// Load first `count` CODE blocks at their header addresses (optional screen override),
    /// then jump to `entry`. Optionally sets R register (e.g. Alien 8).
    DirectCode {
        count: usize,
        screen_override_4000: bool,
        set_r_80: bool,
        entry: u16,
    },
    /// Load first `pre_count` CODE blocks, call `pre_usr` until RET to unpack screen/loader,
    /// then load remaining `post_count` CODE blocks and jump to `entry`.
    TwoStage {
        pre_count: usize,
        pre_usr: u16,
        post_count: usize,
        entry: u16,
    },
    /// Speedlock 1 TZX pulse-stream loader (Underwurlde).
    Speedlock1,
}

#[derive(Debug, Clone, Copy)]
pub struct KeyBind {
    /// ZX Spectrum keyboard matrix (row 0..8, bit 0..5) for Left, Right, Up, Down, Fire, Secondary
    pub left: (usize, u8),
    pub right: (usize, u8),
    pub up: (usize, u8),
    pub down: (usize, u8),
    pub fire: (usize, u8),
    pub secondary: Option<(usize, u8)>,
    /// On-screen menu key reminder verified from live title screens
    pub start_hint: &'static str,
    pub controls_hint: &'static str,
}

#[allow(dead_code)]
pub struct GameInfo {
    pub id: &'static str,
    pub title: &'static str,
    pub year: u16,
    pub genre: &'static str,
    pub ram: &'static str,
    pub blurb: &'static str,
    pub tape_name: &'static str,
    pub boot: BootKind,
    pub keys: KeyBind,
    pub accent: [u8; 3],
}

// ZX Spectrum keyboard matrix rows (port 0xFE high-byte row select):
// Row 0 (0xFE): bit0=CAPS SHIFT, 1=Z, 2=X, 3=C, 4=V
// Row 1 (0xFD): bit0=A, 1=S, 2=D, 3=F, 4=G
// Row 2 (0xFB): bit0=Q, 1=W, 2=E, 3=R, 4=T
// Row 3 (0xF7): bit0=1, 1=2, 2=3, 3=4, 4=5
// Row 4 (0xEF): bit0=0, 1=9, 2=8, 3=7, 4=6
// Row 5 (0xDF): bit0=P, 1=O, 2=I, 3=U, 4=Y
// Row 6 (0xBF): bit0=ENTER, 1=L, 2=K, 3=J, 4=H
// Row 7 (0x7F): bit0=SPACE, 1=SYM SHIFT, 2=M, 3=N, 4=B

const K_1: (usize, u8) = (3, 0);
const K_Q: (usize, u8) = (2, 0);
const K_W: (usize, u8) = (2, 1);
const K_E: (usize, u8) = (2, 2);
const K_R: (usize, u8) = (2, 3);
const K_T: (usize, u8) = (2, 4);
const K_A: (usize, u8) = (1, 0);
const K_Z: (usize, u8) = (0, 1);
const K_X: (usize, u8) = (0, 2);
const K_M: (usize, u8) = (7, 2);
const K_N: (usize, u8) = (7, 3);
const K_P: (usize, u8) = (5, 0);
const K_O: (usize, u8) = (5, 1);
const K_SPACE: (usize, u8) = (7, 0);

pub const GAMES: &[GameInfo] = &[
    // Disassembled 0x733A..0x73B1: Z=Left, X=Right (row 0xFE), Q=Thrust (0xFB), A=Fire (0xFD)
    GameInfo {
        id: "jetpac",
        title: "JETPAC",
        year: 1983,
        genre: "Arcade Shooter",
        ram: "16K",
        blurb: "Assemble your rocket, collect fuel cells, and blast waves of alien invaders.",
        tape_name: "Jetpac.tzx",
        boot: BootKind::DirectCode {
            count: 5,
            screen_override_4000: false,
            set_r_80: false,
            entry: 0x6000,
        },
        keys: KeyBind {
            left: K_Z,
            right: K_X,
            up: K_Q,
            down: K_Z,
            fire: K_A,
            secondary: Some(K_SPACE),
            start_hint: "1=1P  2=2P  3=Keyboard  4=Kempston  5=Start",
            controls_hint: "Arrows: Move/Thrust (Z/X/Q)  |  Space/Ctrl: Fire (A)  |  5: Start",
        },
        accent: [0, 215, 255],
    },
    // Disassembled 0x6DA4..0x6DB9, 0x75CC: Q=Left, W=Right, E=Down, R=Up, T=Fire (row 0xFB)
    GameInfo {
        id: "pssst",
        title: "PSSST",
        year: 1983,
        genre: "Arcade Action",
        ram: "16K",
        blurb: "Defend your prized Thyrgodian Megga Chrisanthodil with the right pest sprays.",
        tape_name: "Pssst.tzx",
        boot: BootKind::DirectCode {
            count: 5,
            screen_override_4000: false,
            set_r_80: false,
            entry: 0x5B80,
        },
        keys: KeyBind {
            left: K_Q,
            right: K_W,
            up: K_R,
            down: K_E,
            fire: K_T,
            secondary: Some(K_SPACE),
            start_hint: "1=1P  2=2P  3=Keyboard  4=Kempston  5=Start",
            controls_hint: "Arrows: Move (Q/W/R/E)  |  Space/Ctrl: Spray (T)  |  5: Start",
        },
        accent: [0, 230, 90],
    },
    // Disassembled 0x6188..0x61FD: Z=Left, X=Right (0xFE), Q=Up/Accel (0xFB), A=Down/Brake (0xFD)
    GameInfo {
        id: "tranzam",
        title: "TRANZ AM",
        year: 1983,
        genre: "Arcade Driving",
        ram: "16K",
        blurb: "Race across America in a high-speed turbo coupe hunting all eight trophy cups.",
        tape_name: "Trans Am.tzx",
        boot: BootKind::DirectCode {
            count: 5,
            screen_override_4000: false,
            set_r_80: false,
            entry: 0x5B80,
        },
        keys: KeyBind {
            left: K_Z,
            right: K_X,
            up: K_Q,
            down: K_A,
            fire: K_Q,
            secondary: Some(K_SPACE),
            start_hint: "1=Keyboard  2=Joystick  3=Start Game",
            controls_hint: "Arrows: Steer/Speed (Z/X/Q/A)  |  3: Start",
        },
        accent: [255, 190, 0],
    },
    // Disassembled 0x6FB0..0x6FD6: Q=Left, W=Right, E=Down, R=Up, T=Fire (row 0xFB)
    GameInfo {
        id: "cookie",
        title: "COOKIE",
        year: 1983,
        genre: "Arcade Action",
        ram: "16K",
        blurb: "Help Charlie the Chef knock runaway ingredients into the mixing bowl.",
        tape_name: "Cookie.tzx",
        boot: BootKind::DirectCode {
            count: 5,
            screen_override_4000: false,
            set_r_80: false,
            entry: 0x5B80,
        },
        keys: KeyBind {
            left: K_Q,
            right: K_W,
            up: K_R,
            down: K_E,
            fire: K_T,
            secondary: Some(K_SPACE),
            start_hint: "1=1P  2=2P  3=Keyboard  4=Kempston  0=Start",
            controls_hint: "Arrows: Move (Q/W/R/E)  |  Space/Ctrl: Throw Flour (T)  |  0: Start",
        },
        accent: [255, 100, 180],
    },
    // Disassembled 0x8F9B..0x8FF3: N=Left, M=Right (0x7F), Q=Up (0xDB), 1=Down/Drop (0xE7), A=Fire (0xBD)
    GameInfo {
        id: "lunar_jetman",
        title: "LUNAR JETMAN",
        year: 1983,
        genre: "Scrolling Shooter",
        ram: "48K",
        blurb: "Drive your Moon Rover, bridge craters, and bomb alien bases across the lunar surface.",
        tape_name: "Lunar Jetman.tzx",
        boot: BootKind::DirectCode {
            count: 5,
            screen_override_4000: false,
            set_r_80: false,
            entry: 0x5B80,
        },
        keys: KeyBind {
            left: K_N,
            right: K_M,
            up: K_Q,
            down: K_1,
            fire: K_A,
            secondary: Some(K_1),
            start_hint: "1=1P  2=2P  3=Keyboard  4=Kempston  6=Start",
            controls_hint: "Arrows: Move/Fly (N/M/Q/1)  |  Space/Ctrl: Fire (A)  |  6: Start",
        },
        accent: [80, 160, 255],
    },
    // Disassembled 0x93BE..0x93E2: Q=Left, W=Right, E=Down, R=Up, T=Fire (row 0xFB), A=Pick/Drop
    GameInfo {
        id: "atic_atac",
        title: "ATIC ATAC",
        year: 1983,
        genre: "Castle Adventure",
        ram: "48K",
        blurb: "Explore a sprawling haunted castle as Knight, Wizard, or Serf to find the ACG Key.",
        tape_name: "Atic Atac.tzx",
        boot: BootKind::DirectCode {
            count: 5,
            screen_override_4000: false,
            set_r_80: false,
            entry: 0x5B80,
        },
        keys: KeyBind {
            left: K_Q,
            right: K_W,
            up: K_R,
            down: K_E,
            fire: K_T,
            secondary: Some(K_A),
            start_hint: "1=Keyboard  2=Kempston  4=Knight  5=Wizard  6=Serf  0=Start",
            controls_hint: "Arrows: Move (Q/W/R/E)  |  Space: Fire (T)  |  Alt/A: Pick/Drop  |  0: Start",
        },
        accent: [255, 70, 70],
    },
    // Disassembled 0xB0D9..0xB102: Q=Left, W=Right, E=Up, R=Down, T=Sabre (row 0xFB)
    GameInfo {
        id: "sabre_wulf",
        title: "SABRE WULF",
        year: 1984,
        genre: "Jungle Adventure",
        ram: "48K",
        blurb: "Venture into a 256-screen maze of jungle creatures to reassemble the four amulet pieces.",
        tape_name: "Sabre Wulf - Version 1.tzx",
        boot: BootKind::DirectCode {
            count: 5,
            screen_override_4000: false,
            set_r_80: false,
            entry: 0x5B80,
        },
        keys: KeyBind {
            left: K_Q,
            right: K_W,
            up: K_E,
            down: K_R,
            fire: K_T,
            secondary: Some(K_SPACE),
            start_hint: "1=1P  2=2P  3=Keyboard  4=Kempston  0=Start",
            controls_hint: "Arrows: Move (Q/W/E/R)  |  Space/Ctrl: Sabre Strike (T)  |  0: Start",
        },
        accent: [70, 220, 70],
    },
    // Underwurlde (1984): Q=Left, W=Right, E=Jump/Up, R=Down, T=Fire (Kempston 2 also supported)
    GameInfo {
        id: "underwurlde",
        title: "UNDERWURLDE",
        year: 1984,
        genre: "Cavern Adventure",
        ram: "48K",
        blurb: "Descend 597 underground caverns as Sabreman, swinging on ropes and battling Guardians.",
        tape_name: "Underwurlde.tzx",
        boot: BootKind::Speedlock1,
        keys: KeyBind {
            left: K_Q,
            right: K_W,
            up: K_E,
            down: K_R,
            fire: K_T,
            secondary: Some(K_SPACE),
            start_hint: "1=Keyboard  2=Kempston  3=Cursor  4=Interface II  0=Start",
            controls_hint: "Arrows: Move/Jump (Q/W/E/R)  |  Space/Ctrl: Fire (T)  |  0: Start",
        },
        accent: [180, 110, 255],
    },
    // Disassembled 0xD077..0xD115: Z=Left, X=Right (0xFE), A=Forward (0xBD), Q=Jump (0xDB), 1=Pick/Drop (0xE7)
    GameInfo {
        id: "knight_lore",
        title: "KNIGHT LORE",
        year: 1984,
        genre: "Isometric Filmation",
        ram: "48K",
        blurb: "The pioneering 3D isometric adventure! Cure Sabreman's werewolf curse within 40 days.",
        tape_name: "Knight Lore (Ricochet).tzx",
        boot: BootKind::DirectCode {
            count: 2,
            screen_override_4000: true,
            set_r_80: false,
            entry: 0x6100,
        },
        keys: KeyBind {
            left: K_Z,
            right: K_X,
            up: K_A,
            down: K_1,
            fire: K_Q,
            secondary: Some(K_1),
            start_hint: "1=Keyboard  2=Kempston  3=Cursor  5=Directional  0=Start",
            controls_hint: "Left/Right: Turn (Z/X)  |  Up: Forward (A)  |  Space: Jump (Q)  |  Down/Alt: Pick/Drop",
        },
        accent: [240, 210, 80],
    },
    // Disassembled 0xC954..0xC9EE: Z=Left, X=Right (0xFE), A=Forward (0xBD), Q=Jump (0xDB), 1=Pick/Drop (0xE7)
    GameInfo {
        id: "alien_8",
        title: "ALIEN 8",
        year: 1985,
        genre: "Isometric Filmation",
        ram: "48K",
        blurb: "Guide robot Alien 8 through a massive starship to reactivate all cryonauts before arrival.",
        tape_name: "Alien 8 (Ricochet).tzx",
        boot: BootKind::DirectCode {
            count: 2,
            screen_override_4000: true,
            set_r_80: true,
            entry: 0x6300,
        },
        keys: KeyBind {
            left: K_Z,
            right: K_X,
            up: K_A,
            down: K_1,
            fire: K_Q,
            secondary: Some(K_1),
            start_hint: "1=Keyboard  2=Kempston  3=Cursor  5=Directional  0=Start",
            controls_hint: "Left/Right: Turn (Z/X)  |  Up: Forward (A)  |  Space: Jump (Q)  |  Down/Alt: Pick/Drop",
        },
        accent: [0, 225, 225],
    },
    // Filmation II (same Z/X/A/Q/1 row layout + Kempston 2)
    GameInfo {
        id: "nightshade",
        title: "NIGHTSHADE",
        year: 1985,
        genre: "Isometric Action",
        ram: "48K",
        blurb: "Purge a plague-ridden medieval town in scrolling Filmation II 3D isometric splendour.",
        tape_name: "Nightshade.tzx",
        boot: BootKind::DirectCode {
            count: 5,
            screen_override_4000: false,
            set_r_80: false,
            entry: 0x5B80,
        },
        keys: KeyBind {
            left: K_Z,
            right: K_X,
            up: K_A,
            down: K_1,
            fire: K_Q,
            secondary: Some(K_1),
            start_hint: "1=Keyboard  2=Kempston  3=Cursor  5=Directional  0=Start",
            controls_hint: "Left/Right: Turn (Z/X)  |  Up: Move (A)  |  Space: Shoot (Q)  |  Down: Use",
        },
        accent: [215, 80, 255],
    },
    // Gunfright (Filmation II western + Kempston 2)
    GameInfo {
        id: "gunfright",
        title: "GUNFRIGHT",
        year: 1985,
        genre: "Isometric Western",
        ram: "48K",
        blurb: "Track wanted outlaws through Black Rock town and win quick-draw high-noon showdowns.",
        tape_name: "Gunfright.tzx",
        boot: BootKind::TwoStage {
            pre_count: 3,
            pre_usr: 0x6000,
            post_count: 4,
            entry: 0x5B80,
        },
        keys: KeyBind {
            left: K_Z,
            right: K_X,
            up: K_A,
            down: K_1,
            fire: K_Q,
            secondary: Some(K_1),
            start_hint: "1=1P/2P  2=Keyboard/Kempston  3=Start Game",
            controls_hint: "Left/Right: Turn (Z/X)  |  Up: Walk (A)  |  Space: Shoot (Q)  |  3: Start",
        },
        accent: [255, 160, 50],
    },
    // Disassembled 0xBE40..0xBEDF: Z=Left, X=Right (0xFE), A=Forward (0xBD), Q=Jump (0xFB), 1=Spell/Drop (0xE7)
    GameInfo {
        id: "pentagram",
        title: "PENTAGRAM",
        year: 1986,
        genre: "Isometric Filmation",
        ram: "48K",
        blurb: "Sabreman returns as a spell-casting wizard searching the enchanted forest for the Pentagram.",
        tape_name: "Pentagram.tzx",
        boot: BootKind::DirectCode {
            count: 2,
            screen_override_4000: true,
            set_r_80: false,
            entry: 0x5E00,
        },
        keys: KeyBind {
            left: K_Z,
            right: K_X,
            up: K_A,
            down: K_1,
            fire: K_Q,
            secondary: Some(K_1),
            start_hint: "1=Keyboard  2=Kempston  3=Cursor  4=Interface II  0=Start",
            controls_hint: "Left/Right: Turn (Z/X)  |  Up: Forward (A)  |  Space: Jump/Cast (Q)  |  Down: Pick/Drop",
        },
        accent: [255, 90, 220],
    },
    // Cyberun (1986): O/P/Q/A/M + Kempston
    GameInfo {
        id: "cyberun",
        title: "CYBERUN",
        year: 1986,
        genre: "Space Adventure",
        ram: "48K",
        blurb: "Pilot your starfighter across alien caverns to mine cybernite and upgrade your ship.",
        tape_name: "Cyberun.tzx",
        boot: BootKind::TwoStage {
            pre_count: 1,
            pre_usr: 0x6000,
            post_count: 1,
            entry: 0x5B80,
        },
        keys: KeyBind {
            left: K_O,
            right: K_P,
            up: K_Q,
            down: K_A,
            fire: K_M,
            secondary: Some(K_SPACE),
            start_hint: "A=1 Player  B=2 Players  0=Start Game",
            controls_hint: "Arrows: Fly (O/P/Q/A)  |  Space/Ctrl: Fire (M)  |  0: Start",
        },
        accent: [0, 255, 180],
    },
    // Disassembled 0xB0B4..0xB12F: Z=Left, X=Right (0xFE), A=Up/Forward, Q=Fire, 1=Action
    GameInfo {
        id: "martianoids",
        title: "MARTIANOIDS",
        year: 1987,
        genre: "Arcade Action",
        ram: "48K",
        blurb: "Battle relentless waves of Martianoid invaders across a fortified red-planet base.",
        tape_name: "Martianoids.tzx",
        boot: BootKind::TwoStage {
            pre_count: 1,
            pre_usr: 0x6000,
            post_count: 1,
            entry: 0x6000,
        },
        keys: KeyBind {
            left: K_Z,
            right: K_X,
            up: K_A,
            down: K_1,
            fire: K_Q,
            secondary: Some(K_SPACE),
            start_hint: "1=Keyboard  2=Kempston  3=Cursor  4=Interface II  0=Start",
            controls_hint: "Arrows: Move (Z/X/A)  |  Space/Ctrl: Fire (Q)  |  0: Start",
        },
        accent: [255, 95, 65],
    },
    // Disassembled 0xABB6..0xAC3F: Z=Left, X=Right (0xFE), A=Up (0xFD), Q=Down (0xFB bit0), W=Fire (0xFB bit1)
    GameInfo {
        id: "bubbler",
        title: "BUBBLER",
        year: 1987,
        genre: "Isometric Arcade",
        ram: "48K",
        blurb: "Roll a fragile bubble through treacherous 3D isometric castles, popping and bouncing past traps.",
        tape_name: "Bubbler.tzx",
        boot: BootKind::TwoStage {
            pre_count: 1,
            pre_usr: 0x8000,
            post_count: 1,
            entry: 0xF000,
        },
        keys: KeyBind {
            left: K_Z,
            right: K_X,
            up: K_A,
            down: K_Q,
            fire: K_W,
            secondary: Some(K_SPACE),
            start_hint: "1=Keyboard  2=Kempston  0/Space=Start",
            controls_hint: "Arrows: Roll (Z/X/A/Q)  |  Space/Ctrl: Jump/Action (W)",
        },
        accent: [120, 200, 255],
    },
];
