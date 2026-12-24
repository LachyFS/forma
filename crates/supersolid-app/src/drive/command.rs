//! The words a script may say, one command per line.
use anyhow::{Context as _, Result, bail, ensure};

/// The smallest window a person can make.
pub(super) const SMALLEST: (f32, f32) = (1000.0, 650.0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub command: bool,
}

impl Modifiers {
    pub(super) const NONE: Self = Self {
        shift: false,
        control: false,
        alt: false,
        command: false,
    };

    /// Adds the modifier with this name, and says whether there is one.
    fn add(&mut self, name: &str) -> bool {
        match name.to_ascii_lowercase().as_str() {
            "shift" => self.shift = true,
            "ctrl" | "control" => self.control = true,
            "alt" | "option" | "opt" => self.alt = true,
            "cmd" | "command" => self.command = true,
            _ => return false,
        }
        true
    }

    /// Reads `shift`, `cmd-shift` or `cmd+shift`.
    fn read(word: &str) -> Option<Self> {
        let mut modifiers = Self::default();
        word.split(['-', '+'])
            .all(|name| modifiers.add(name))
            .then_some(modifiers)
    }

    fn and(self, other: Self) -> Self {
        Self {
            shift: self.shift || other.shift,
            control: self.control || other.control,
            alt: self.alt || other.alt,
            command: self.command || other.command,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Button {
    #[default]
    Left,
    Right,
    Middle,
}

impl Button {
    fn read(word: &str) -> Option<Self> {
        match word.to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "middle" => Some(Self::Middle),
            _ => None,
        }
    }
}

/// A key and what is held with it: `cmd-shift-e`, `enter` or `?`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Chord {
    pub modifiers: Modifiers,
    /// A name in lower case, or one character.
    pub key: String,
}

impl Chord {
    fn read(word: &str) -> Result<Self> {
        let mut modifiers = Modifiers::default();
        let mut rest = word;
        // The last character is a key of its own, so `cmd--` and `+` work.
        while let Some((name, after)) = rest.split_once(['-', '+'])
            && !after.is_empty()
            && modifiers.add(name)
        {
            rest = after;
        }
        ensure!(!rest.is_empty(), "a key is missing in {word:?}");
        if rest.chars().count() == 1 {
            return Ok(Self {
                modifiers,
                key: rest.to_owned(),
            });
        }
        let name = rest.to_ascii_lowercase();
        let key = match name.as_str() {
            "return" => "enter",
            "esc" => "escape",
            "del" => "delete",
            other => other,
        };
        ensure!(
            key_code(key).is_some(),
            "there is no key called {rest:?}; keys are one character, or {}",
            NAMED_KEYS
                .iter()
                .map(|(name, _)| *name)
                .collect::<Vec<_>>()
                .join(", ")
        );
        Ok(Self {
            modifiers,
            key: key.to_owned(),
        })
    }
}

/// Keys that type nothing, with their place on every Mac keyboard.
pub(super) const NAMED_KEYS: &[(&str, u16)] = &[
    ("enter", 36),
    ("tab", 48),
    ("space", 49),
    ("backspace", 51),
    ("escape", 53),
    ("delete", 117),
    ("home", 115),
    ("end", 119),
    ("pageup", 116),
    ("pagedown", 121),
    ("left", 123),
    ("right", 124),
    ("down", 125),
    ("up", 126),
    ("f1", 122),
    ("f2", 120),
    ("f3", 99),
    ("f4", 118),
    ("f5", 96),
    ("f6", 97),
    ("f7", 98),
    ("f8", 100),
    ("f9", 101),
    ("f10", 109),
    ("f11", 103),
    ("f12", 111),
];

pub(super) fn key_code(name: &str) -> Option<u16> {
    NAMED_KEYS
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, code)| *code)
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Command {
    Move {
        to: (f32, f32),
    },
    Click {
        at: (f32, f32),
        button: Button,
        modifiers: Modifiers,
        count: u8,
    },
    Press {
        at: Option<(f32, f32)>,
        button: Button,
        modifiers: Modifiers,
    },
    Release {
        at: Option<(f32, f32)>,
    },
    Drag {
        from: (f32, f32),
        to: (f32, f32),
        steps: Option<u32>,
        button: Button,
        modifiers: Modifiers,
    },
    /// Two fingers on a trackpad, in points.
    Scroll {
        at: (f32, f32),
        by: (f32, f32),
        modifiers: Modifiers,
    },
    /// The wheel of a mouse, in notches.
    Wheel {
        at: (f32, f32),
        notches: f32,
        modifiers: Modifiers,
    },
    /// A pinch on a trackpad. 1 doubles the size, -0.5 halves it.
    Zoom {
        at: (f32, f32),
        by: f32,
    },
    Keys(Vec<Chord>),
    Type(String),
    Wait {
        seconds: f32,
    },
    Shot {
        name: String,
        /// Left, top, width and height of the part to keep.
        part: Option<[f32; 4]>,
        /// One pixel per point instead of every pixel.
        small: bool,
    },
    /// Everything that can be read, or only what has these words in it.
    Look {
        find: Option<String>,
    },
    Resize {
        width: f32,
        height: f32,
    },
    /// The answer to a file dialog, or `None` to cancel it.
    Dialog(Option<String>),
    /// The names of the menu and the item, or nothing to list all of them.
    Menu(Vec<String>),
    Help,
    Quit,
}

pub(super) const HELP: &[&str] = &[
    "move X Y: move the pointer; points from the top left of the window",
    "click X Y [left|right|middle] [shift|cmd|alt|ctrl, joined with -] [2 for a double click]",
    "drag X1 Y1 X2 Y2 [STEPS] [left|right|middle] [modifiers]",
    "press [X Y] [button] [modifiers], then move, then release [X Y]: a drag in your own time",
    "scroll X Y DX DY [modifiers]: two fingers on a trackpad, in points",
    "wheel X Y NOTCHES [modifiers]: a mouse wheel; positive turns it away from you",
    "zoom X Y AMOUNT: a pinch on a trackpad; 0.5 makes things larger, -0.5 smaller",
    "key CHORD [CHORD...]: such as key cmd-shift-e, key enter, key escape",
    "type \"TEXT\": press the keys that type the text",
    "wait [SECONDS]: until nothing is pending, at most 30 seconds unless you say otherwise",
    "look: the text and controls that can be read, what is under the pointer, and the tooltip; look WORDS keeps only what has these words",
    "shot NAME [small] [X Y WIDTH HEIGHT]: a picture of the window, or of a part of it",
    "dialog PATH, or dialog cancel: answers the file dialog that is open, or else the next one",
    "menu, or menu File > Save as…: the menu bar, which the Mac draws outside the window",
    "resize WIDTH HEIGHT",
    "quit",
];

/// Splits a line at spaces. Double quotes keep spaces together, and `\"`,
/// `\\`, `\n` and `\t` work inside them.
fn words(line: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut characters = line.chars().peekable();
    loop {
        while characters.next_if(|c| c.is_whitespace()).is_some() {}
        let Some(first) = characters.peek() else {
            return Ok(words);
        };
        let mut word = String::new();
        if *first == '"' {
            characters.next();
            loop {
                match characters.next().context("a closing quote is missing")? {
                    '"' => break,
                    '\\' => match characters.next().context("a closing quote is missing")? {
                        'n' => word.push('\n'),
                        't' => word.push('\t'),
                        other => word.push(other),
                    },
                    other => word.push(other),
                }
            }
        } else {
            while let Some(c) = characters.next_if(|c| !c.is_whitespace()) {
                word.push(c);
            }
        }
        words.push(word);
    }
}

/// The words after the command, taken from the left.
struct Arguments<'a> {
    words: std::iter::Peekable<std::slice::Iter<'a, String>>,
}

impl Arguments<'_> {
    fn number(&mut self, what: &str) -> Result<f32> {
        let word = self
            .words
            .next()
            .with_context(|| format!("{what} is missing"))?;
        read_number(word).with_context(|| format!("{what} has to be a number, not {word:?}"))
    }

    fn point(&mut self) -> Result<(f32, f32)> {
        Ok((self.number("x")?, self.number("y")?))
    }

    /// A point, if the next word is a number.
    fn maybe_point(&mut self) -> Result<Option<(f32, f32)>> {
        if self
            .words
            .peek()
            .is_some_and(|word| read_number(word).is_some())
        {
            return Ok(Some(self.point()?));
        }
        Ok(None)
    }

    /// The button, modifiers and whole number that may follow, in any order.
    fn rest(&mut self) -> Result<(Button, Modifiers, Option<u32>)> {
        let (mut button, mut modifiers, mut number) = (Button::Left, Modifiers::NONE, None);
        for word in self.words.by_ref() {
            if let Some(read) = Button::read(word) {
                button = read;
            } else if let Some(read) = Modifiers::read(word) {
                modifiers = modifiers.and(read);
            } else if let Ok(read) = word.parse() {
                number = Some(read);
            } else {
                bail!(
                    "{word:?} is not a button (left, right, middle), a modifier (shift, cmd, alt, ctrl) or a whole number"
                );
            }
        }
        Ok((button, modifiers, number))
    }

    fn end(&mut self) -> Result<()> {
        match self.words.next() {
            Some(word) => bail!("nothing was expected at {word:?}"),
            None => Ok(()),
        }
    }
}

fn read_number(word: &str) -> Option<f32> {
    word.parse().ok().filter(|value: &f32| value.is_finite())
}

impl Command {
    /// Reads one line. The error is a sentence for the person writing it.
    pub(super) fn parse(line: &str) -> Result<Self> {
        let words = words(line)?;
        let (name, arguments) = words.split_first().context("the line is empty")?;
        // Text after these is taken as it stands, so quotes are optional.
        let text = line.trim_start();
        let text = text.get(name.len()..).unwrap_or_default().trim();
        let mut rest = Arguments {
            words: arguments.iter().peekable(),
        };
        let command = match name.to_ascii_lowercase().as_str() {
            "move" => Self::Move { to: rest.point()? },
            "click" => {
                let at = rest.point()?;
                let (button, modifiers, count) = rest.rest()?;
                let count = count.unwrap_or(1);
                ensure!((1..=3).contains(&count), "a click counts 1, 2 or 3");
                Self::Click {
                    at,
                    button,
                    modifiers,
                    count: count as u8,
                }
            }
            "press" => {
                let at = rest.maybe_point()?;
                let (button, modifiers, _) = rest.rest()?;
                Self::Press {
                    at,
                    button,
                    modifiers,
                }
            }
            "release" => Self::Release {
                at: rest.maybe_point()?,
            },
            "drag" => {
                let (from, to) = (rest.point()?, rest.point()?);
                let (button, modifiers, steps) = rest.rest()?;
                if let Some(steps) = steps {
                    ensure!((1..=600).contains(&steps), "a drag takes 1 to 600 steps");
                }
                Self::Drag {
                    from,
                    to,
                    steps,
                    button,
                    modifiers,
                }
            }
            "scroll" => {
                let at = rest.point()?;
                let by = (rest.number("dx")?, rest.number("dy")?);
                let (_, modifiers, _) = rest.rest()?;
                Self::Scroll { at, by, modifiers }
            }
            "wheel" => {
                let at = rest.point()?;
                let notches = rest.number("the number of notches")?;
                let (_, modifiers, _) = rest.rest()?;
                Self::Wheel {
                    at,
                    notches,
                    modifiers,
                }
            }
            "zoom" => Self::Zoom {
                at: rest.point()?,
                by: rest.number("the amount")?,
            },
            "key" => {
                ensure!(
                    !arguments.is_empty(),
                    "say which key, such as key cmd-z or key enter"
                );
                Self::Keys(
                    arguments
                        .iter()
                        .flat_map(|word| word.split_whitespace())
                        .map(Chord::read)
                        .collect::<Result<_>>()?,
                )
            }
            "type" => {
                let text = match arguments {
                    [only] if text.starts_with('"') => only.clone(),
                    _ => text.to_owned(),
                };
                ensure!(!text.is_empty(), "say what to type, such as type \"25.4\"");
                Self::Type(text)
            }
            "wait" => {
                let seconds = match arguments.first() {
                    Some(_) => rest.number("the number of seconds")?,
                    None => 30.0,
                };
                ensure!(
                    (0.0..=120.0).contains(&seconds),
                    "wait takes 0 to 120 seconds"
                );
                Self::Wait { seconds }
            }
            "shot" => {
                let name = rest
                    .words
                    .next()
                    .context("say how to call the picture, such as shot after-extrude")?
                    .trim_end_matches(".png")
                    .to_owned();
                ensure!(
                    !name.is_empty()
                        && name
                            .chars()
                            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.')),
                    "a picture's name is made of letters, digits, - and _"
                );
                let small = rest.words.next_if(|word| *word == "small").is_some();
                let part = match rest.maybe_point()? {
                    Some((x, y)) => {
                        Some([x, y, rest.number("the width")?, rest.number("the height")?])
                    }
                    None => None,
                };
                let small = small || rest.words.next_if(|word| *word == "small").is_some();
                Self::Shot { name, part, small }
            }
            "look" => {
                let find = text.trim_matches('"').trim();
                Self::Look {
                    find: (!find.is_empty()).then(|| find.to_owned()),
                }
            }
            "resize" => {
                let (width, height) = (rest.number("the width")?, rest.number("the height")?);
                check_size(width, height)?;
                Self::Resize { width, height }
            }
            "dialog" => {
                ensure!(
                    !text.is_empty(),
                    "say dialog PATH with the file to choose, or dialog cancel"
                );
                let path = match arguments {
                    [only] => only.as_str(),
                    _ => text,
                };
                Self::Dialog((path != "cancel").then(|| path.to_owned()))
            }
            "menu" => Self::Menu(
                text.trim_matches('"')
                    .split('>')
                    .map(|name| name.trim().to_owned())
                    .filter(|name| !name.is_empty())
                    .collect(),
            ),
            "help" => Self::Help,
            "quit" => Self::Quit,
            other => bail!(
                "there is no command {other:?}; the commands are move, click, drag, press, release, scroll, wheel, zoom, key, type, wait, look, shot, dialog, menu, resize, help and quit"
            ),
        };
        if !matches!(
            command,
            Self::Keys(_)
                | Self::Type(_)
                | Self::Look { .. }
                | Self::Dialog(_)
                | Self::Menu(_)
                | Self::Wait { .. }
        ) {
            rest.end()?;
        }
        Ok(command)
    }
}

pub(super) fn check_size(width: f32, height: f32) -> Result<()> {
    ensure!(
        width >= SMALLEST.0 && height >= SMALLEST.1,
        "the window can be no smaller than {} by {}",
        SMALLEST.0,
        SMALLEST.1
    );
    ensure!(
        width <= 4096.0 && height <= 4096.0,
        "the window can be no larger than 4096 by 4096 here"
    );
    Ok(())
}

/// Reads `1512x884`.
pub(super) fn read_size(text: &str) -> Result<(f32, f32)> {
    let size = text
        .split_once(['x', 'X'])
        .and_then(|(w, h)| Some((read_number(w)?, read_number(h)?)))
        .with_context(|| format!("--size takes a size such as 1512x884, not {text:?}"))?;
    check_size(size.0, size.1)?;
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(line: &str) -> Command {
        Command::parse(line).unwrap_or_else(|error| panic!("{line}: {error:#}"))
    }

    fn refused(line: &str) -> String {
        match Command::parse(line) {
            Ok(command) => panic!("{line} was read as {command:?}"),
            Err(error) => format!("{error:#}"),
        }
    }

    const SHIFT: Modifiers = Modifiers {
        shift: true,
        ..Modifiers::NONE
    };

    #[test]
    fn clicks_take_a_button_modifiers_and_a_count_in_any_order() {
        assert_eq!(
            read("click 10 20.5"),
            Command::Click {
                at: (10.0, 20.5),
                button: Button::Left,
                modifiers: Modifiers::NONE,
                count: 1,
            }
        );
        let double = Command::Click {
            at: (10.0, 20.0),
            button: Button::Right,
            modifiers: Modifiers {
                shift: true,
                command: true,
                ..Modifiers::NONE
            },
            count: 2,
        };
        assert_eq!(read("click 10 20 right cmd-shift 2"), double);
        assert_eq!(read("click 10 20 2 shift cmd right"), double);
        assert!(refused("click 10").contains("y is missing"));
        assert!(refused("click a 10").contains("x has to be a number"));
        assert!(refused("click 1 2 sideways").contains("sideways"));
        assert!(refused("click 1 2 9").contains("1, 2 or 3"));
    }

    #[test]
    fn drags_and_holds_name_both_ends() {
        assert_eq!(
            read("drag 1 2 -3 4 12 shift middle"),
            Command::Drag {
                from: (1.0, 2.0),
                to: (-3.0, 4.0),
                steps: Some(12),
                button: Button::Middle,
                modifiers: SHIFT,
            }
        );
        assert_eq!(
            read("press shift"),
            Command::Press {
                at: None,
                button: Button::Left,
                modifiers: SHIFT,
            }
        );
        assert_eq!(
            read("release 4 5"),
            Command::Release {
                at: Some((4.0, 5.0))
            }
        );
        assert!(refused("release now").contains("now"));
        assert!(refused("drag 1 2 3 4 0").contains("1 to 600"));
    }

    #[test]
    fn chords_read_modifiers_names_and_single_characters() {
        let command = Modifiers {
            command: true,
            ..Modifiers::NONE
        };
        let chord = |modifiers, key: &str| Chord {
            modifiers,
            key: key.into(),
        };
        assert_eq!(
            read("key \"cmd-shift-e\""),
            Command::Keys(vec![chord(
                Modifiers {
                    shift: true,
                    ..command
                },
                "e"
            )])
        );
        assert_eq!(
            read("key cmd-- cmd+= - Return Esc ?"),
            Command::Keys(vec![
                chord(command, "-"),
                chord(command, "="),
                chord(Modifiers::NONE, "-"),
                chord(Modifiers::NONE, "enter"),
                chord(Modifiers::NONE, "escape"),
                chord(Modifiers::NONE, "?"),
            ])
        );
        assert!(refused("key cmd-banana").contains("banana"));
        assert!(refused("key").contains("which key"));
    }

    #[test]
    fn text_is_typed_as_it_stands_with_or_without_quotes() {
        assert_eq!(read("type \"25.4\""), Command::Type("25.4".into()));
        assert_eq!(read("type 25.4 mm"), Command::Type("25.4 mm".into()));
        assert_eq!(
            read(r#"type "a \"b\" c ""#),
            Command::Type("a \"b\" c ".into())
        );
        assert!(refused("type \"25").contains("closing quote"));
        assert!(refused("type").contains("what to type"));
    }

    #[test]
    fn dialogs_and_menus_keep_spaces() {
        assert_eq!(
            read("dialog my plate.stl"),
            Command::Dialog(Some("my plate.stl".into()))
        );
        assert_eq!(
            read("dialog \"/tmp/a b.stl\""),
            Command::Dialog(Some("/tmp/a b.stl".into()))
        );
        assert_eq!(read("dialog cancel"), Command::Dialog(None));
        assert_eq!(
            read("menu File > Export STL…"),
            Command::Menu(vec!["File".into(), "Export STL…".into()])
        );
        assert_eq!(read("menu"), Command::Menu(Vec::new()));
    }

    #[test]
    fn pictures_can_be_cut_and_cannot_leave_the_folder() {
        assert_eq!(
            read("shot top-bar.png small 0 0 400 40"),
            Command::Shot {
                name: "top-bar".into(),
                part: Some([0.0, 0.0, 400.0, 40.0]),
                small: true,
            }
        );
        assert_eq!(
            read("shot a 0 0 400 40 small"),
            Command::Shot {
                name: "a".into(),
                part: Some([0.0, 0.0, 400.0, 40.0]),
                small: true,
            }
        );
        assert!(refused("shot ../a").contains("letters, digits"));
        assert!(refused("shot").contains("how to call"));
    }

    #[test]
    fn sizes_stay_within_what_a_person_can_reach() {
        assert_eq!(read_size("1512x884").unwrap(), (1512.0, 884.0));
        assert!(read_size("800x600").is_err());
        assert!(read_size("wide").is_err());
        assert!(refused("resize 900 700").contains("1000 by 650"));
        assert_eq!(
            read("resize 1200 700"),
            Command::Resize {
                width: 1200.0,
                height: 700.0
            }
        );
    }

    #[test]
    fn unknown_words_are_explained() {
        assert!(refused("fly 1 2").contains("click, drag"));
        assert!(refused("quit now").contains("now"));
        assert_eq!(read("look"), Command::Look { find: None });
        assert_eq!(
            read("look rot & scale"),
            Command::Look {
                find: Some("rot & scale".into())
            }
        );
        assert!(refused("   ").contains("empty"));
        assert!(refused("\"a\u{e9}\" 1").contains("there is no command"));
        assert_eq!(read("wait"), Command::Wait { seconds: 30.0 });
        assert_eq!(read("wait 2.5"), Command::Wait { seconds: 2.5 });
    }
}
