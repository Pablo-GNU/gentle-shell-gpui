//! Which desktop-control inputs need the user's confirmation first: a click
//! or key that presses something that sends, pays or deletes, Return in a
//! message composer, and anything aimed at an element nobody could read
//! (fails closed). Ported from Gentle Dot's risk rules, with neutral roles
//! the platform readers (macOS AX, Windows UI Automation, Linux AT-SPI) map
//! theirs to, and a structured [`Risk`] the app words in the user's language.

#[cfg(any(windows, test))]
pub mod windows;

/// Words that make an action risky, in English and Spanish. `place order` is a phrase.
const RISKY: &[&str] = &[
    "send",
    "pay",
    "buy",
    "purchase",
    "delete",
    "remove",
    "submit",
    "confirm",
    "transfer",
    "place order",
    "checkout",
    "enviar",
    "pagar",
    "comprar",
    "eliminar",
    "borrar",
    "confirmar",
    "transferir",
];

/// Extra words that make a text field send-like (a chat or comment composer),
/// where Return usually sends.
const SEND_LIKE_FIELD: &[&str] = &[
    "message",
    "messages",
    "reply",
    "comment",
    "chat",
    "post",
    "mensaje",
    "mensajes",
    "responder",
    "respuesta",
    "comentario",
    "comentar",
    "publicar",
];

/// An element's role, as the platform reader maps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Button,
    MenuItem,
    Link,
    TextField,
    /// A window, pane or group: hit, it means the real control is unknown.
    Container,
    #[default]
    Other,
}

/// What the accessibility API reports about an element: its role and its
/// title, description and value joined into one label.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Element {
    pub role: Role,
    pub label: String,
}

/// The focused element and its window's default button, if any.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Focus {
    pub element: Element,
    pub is_default_button: bool,
    pub default_button: Option<Element>,
    /// The reader can't tell the window's default button: Return outside
    /// a button may press one, so it asks.
    pub default_unknown: bool,
}

/// An input, with what the reader could see of its target (`None`: nothing).
#[derive(Debug, Clone, Copy)]
pub enum Act<'a> {
    /// A click: the element under the point first, then its ancestors.
    Click(Option<&'a [Element]>),
    /// Return (or Enter).
    Return(Option<&'a Focus>),
    /// Space: it presses a focused button.
    Space(Option<&'a Focus>),
    /// Typed text: a newline presses Return and a space presses a focused button.
    Type(&'a str, Option<&'a Focus>),
    /// Any other input (scrolling, other keys).
    Other,
}

/// Why an input needs a confirmation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Risk {
    /// It presses a button, menu item or link whose text is risky.
    Press { role: Role, label: String },
    /// It presses the window's default button.
    DefaultButton { label: String },
    /// Return in a field where it may send (a risky or message-like field).
    SendField { label: String },
    /// Nobody could read what it reaches.
    Unreadable,
}

/// The first risky word or phrase in `text`, on whole words, case-insensitively.
pub fn risky_word(text: &str) -> Option<&'static str> {
    find_in(text, RISKY)
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The first entry of `list` found in `text` as whole words, in order.
fn find_in(text: &str, list: &[&'static str]) -> Option<&'static str> {
    let words = words(text);
    list.iter().copied().find(|entry| {
        let entry: Vec<&str> = entry.split(' ').collect();
        words
            .windows(entry.len())
            .any(|window| window.iter().zip(&entry).all(|(a, b)| a == b))
    })
}

impl Element {
    fn is_pressable(&self) -> bool {
        matches!(self.role, Role::Button | Role::MenuItem | Role::Link)
    }
}

/// A pressable element in `chain` (the one under the point or an ancestor)
/// whose own text, or the text of the elements inside it, is risky.
fn risky_click(chain: &[Element]) -> Option<Risk> {
    let pressable = chain.iter().position(Element::is_pressable)?;
    let label = chain[..=pressable]
        .iter()
        .map(|e| e.label.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    risky_word(&label).map(|_| Risk::Press {
        role: chain[pressable].role,
        label,
    })
}

/// Space presses the focused button; in a field it only types a space.
fn risky_space(focus: &Focus) -> Option<Risk> {
    let element = &focus.element;
    let label = element.label.trim().to_string();
    if focus.is_default_button {
        return Some(Risk::DefaultButton { label });
    }
    (element.is_pressable() && risky_word(&label).is_some()).then_some(Risk::Press {
        role: element.role,
        label,
    })
}

fn risky_return(focus: &Focus) -> Option<Risk> {
    if let Some(risk) = risky_space(focus) {
        return Some(risk);
    }
    let element = &focus.element;
    let label = element.label.trim();
    if element.role == Role::TextField
        && (risky_word(label).is_some() || find_in(label, SEND_LIKE_FIELD).is_some())
    {
        return Some(Risk::SendField {
            label: label.to_string(),
        });
    }
    if focus.default_unknown && !element.is_pressable() {
        return Some(Risk::Unreadable);
    }
    let default = focus.default_button.as_ref()?.label.trim();
    risky_word(default).map(|_| Risk::DefaultButton {
        label: default.to_string(),
    })
}

/// Why `act` needs a confirmation, or `None` when it doesn't.
pub fn assess(act: Act<'_>) -> Option<Risk> {
    match act {
        // Only a container under the point: the control there is unknown.
        Act::Click(Some(chain)) if chain.first().is_some_and(|e| e.role == Role::Container) => {
            Some(Risk::Unreadable)
        }
        Act::Click(chain) => chain.map_or(Some(Risk::Unreadable), risky_click),
        Act::Return(focus) => focus.map_or(Some(Risk::Unreadable), risky_return),
        Act::Space(focus) => focus.map_or(Some(Risk::Unreadable), risky_space),
        Act::Type(text, focus) => {
            let newline = text.contains('\n');
            let space = text.contains(' ');
            match focus {
                None => (newline || space).then_some(Risk::Unreadable),
                Some(focus) => newline
                    .then(|| risky_return(focus))
                    .flatten()
                    .or_else(|| space.then(|| risky_space(focus)).flatten()),
            }
        }
        Act::Other => None,
    }
}

/// The risk of a `gentle-screen` input op, given what the platform reader
/// saw: the element under the click point (then its ancestors) and the
/// focused element. `None` for what it couldn't read, which fails closed.
/// Keys: Return or Space in any chord (`ctrl+enter` sends too) are checked.
pub fn op_risk(
    op: &crate::screen::Op,
    under: Option<&[Element]>,
    focus: Option<&Focus>,
) -> Option<Risk> {
    use crate::screen::{Key, Op, parse_keys};
    match op {
        Op::Click { .. } => assess(Act::Click(under)),
        Op::Type { text, .. } => assess(Act::Type(text, focus)),
        // Keys it can't read are checked by the op itself, which refuses them.
        Op::Key { keys, .. } => parse_keys(keys)
            .ok()?
            .iter()
            .find_map(|chord| match chord.key {
                Key::Enter => assess(Act::Return(focus)),
                Key::Space => assess(Act::Space(focus)),
                _ => None,
            }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(role: Role, label: &str) -> Element {
        Element {
            role,
            label: label.into(),
        }
    }

    fn focus(element: Element) -> Focus {
        Focus {
            element,
            ..Focus::default()
        }
    }

    #[test]
    fn english_and_spanish_words_match_whole_and_case_insensitively() {
        assert_eq!(risky_word("SEND now"), Some("send"));
        assert_eq!(risky_word("Pagar ahora"), Some("pagar"));
        assert_eq!(risky_word("Eliminar conversación"), Some("eliminar"));
        assert_eq!(risky_word("Place Order"), Some("place order"));
        assert_eq!(risky_word("Sender settings"), None);
        assert_eq!(risky_word("order placed"), None);
        assert_eq!(risky_word(""), None);
    }

    #[test]
    fn clicking_a_risky_button_menu_item_or_link_is_risky() {
        for role in [Role::Button, Role::MenuItem, Role::Link] {
            let chain = [element(role, "Delete account")];
            assert_eq!(
                assess(Act::Click(Some(&chain))),
                Some(Risk::Press {
                    role,
                    label: "Delete account".into()
                })
            );
        }
    }

    #[test]
    fn a_click_inside_a_risky_button_counts_the_button() {
        let chain = [element(Role::Other, "Send"), element(Role::Button, "")];
        assert_eq!(
            assess(Act::Click(Some(&chain))),
            Some(Risk::Press {
                role: Role::Button,
                label: "Send".into()
            })
        );
    }

    #[test]
    fn harmless_clicks_are_not_risky() {
        assert_eq!(
            assess(Act::Click(Some(&[element(Role::Button, "Open")]))),
            None
        );
        // Risky text that nothing presses (a paragraph).
        assert_eq!(
            assess(Act::Click(Some(&[element(Role::Other, "Delete")]))),
            None
        );
        assert_eq!(assess(Act::Click(Some(&[]))), None);
    }

    #[test]
    fn an_unreadable_target_needs_a_confirmation() {
        assert_eq!(assess(Act::Click(None)), Some(Risk::Unreadable));
        assert_eq!(assess(Act::Return(None)), Some(Risk::Unreadable));
        assert_eq!(assess(Act::Space(None)), Some(Risk::Unreadable));
        assert_eq!(assess(Act::Type("hi\n", None)), Some(Risk::Unreadable));
        assert_eq!(assess(Act::Type("hi there", None)), Some(Risk::Unreadable));
    }

    #[test]
    fn typing_a_single_word_into_anything_is_not_risky() {
        assert_eq!(assess(Act::Type("hello", None)), None);
        assert_eq!(
            assess(Act::Type(
                "hello",
                Some(&focus(element(Role::Button, "Send")))
            )),
            None
        );
    }

    #[test]
    fn return_on_the_default_button_is_risky() {
        let f = Focus {
            element: element(Role::Button, "OK"),
            is_default_button: true,
            default_button: None,
            default_unknown: false,
        };
        assert_eq!(
            assess(Act::Return(Some(&f))),
            Some(Risk::DefaultButton { label: "OK".into() })
        );
        assert_eq!(
            assess(Act::Space(Some(&f))),
            Some(Risk::DefaultButton { label: "OK".into() })
        );
    }

    #[test]
    fn return_or_space_on_a_risky_button_is_risky() {
        let f = focus(element(Role::Button, "Pay now"));
        let press = Some(Risk::Press {
            role: Role::Button,
            label: "Pay now".into(),
        });
        assert_eq!(assess(Act::Return(Some(&f))), press);
        assert_eq!(assess(Act::Space(Some(&f))), press);
    }

    #[test]
    fn return_in_a_message_field_may_send() {
        for label in ["Write a message", "Escribe un comentario", "Confirm code"] {
            let f = focus(element(Role::TextField, label));
            assert_eq!(
                assess(Act::Return(Some(&f))),
                Some(Risk::SendField {
                    label: label.into()
                }),
                "{label}"
            );
            assert_eq!(
                assess(Act::Type("hi\n", Some(&f))),
                Some(Risk::SendField {
                    label: label.into()
                })
            );
        }
    }

    #[test]
    fn return_with_a_risky_default_button_in_the_window_is_risky() {
        let f = Focus {
            element: element(Role::TextField, "Name"),
            is_default_button: false,
            default_button: Some(element(Role::Button, "Submit")),
            default_unknown: false,
        };
        assert_eq!(
            assess(Act::Return(Some(&f))),
            Some(Risk::DefaultButton {
                label: "Submit".into()
            })
        );
        // Space in a field only types a space.
        assert_eq!(assess(Act::Space(Some(&f))), None);
    }

    #[test]
    fn return_in_an_ordinary_field_is_not_risky() {
        let f = focus(element(Role::TextField, "Search"));
        assert_eq!(assess(Act::Return(Some(&f))), None);
        assert_eq!(assess(Act::Type("two words\n", Some(&f))), None);
    }

    #[test]
    fn typed_spaces_on_a_risky_focused_button_are_risky() {
        let f = focus(element(Role::Button, "Borrar"));
        assert_eq!(
            assess(Act::Type("a b", Some(&f))),
            Some(Risk::Press {
                role: Role::Button,
                label: "Borrar".into()
            })
        );
    }

    #[test]
    fn other_input_is_never_risky() {
        assert_eq!(assess(Act::Other), None);
    }
}

#[cfg(test)]
mod op_tests {
    use super::*;
    use crate::screen::parse_args;

    fn op(line: &str) -> crate::screen::Op {
        parse_args(&line.split(' ').map(String::from).collect::<Vec<_>>()).unwrap()
    }

    fn field(label: &str) -> Focus {
        Focus {
            element: Element {
                role: Role::TextField,
                label: label.into(),
            },
            ..Focus::default()
        }
    }

    #[test]
    fn unread_clicks_and_submitting_keys_fail_closed() {
        assert_eq!(
            op_risk(&op("click 1 10 10"), None, None),
            Some(Risk::Unreadable)
        );
        assert_eq!(
            op_risk(&op("key 1 tab enter"), None, None),
            Some(Risk::Unreadable)
        );
        assert_eq!(
            op_risk(&op("key 1 ctrl+enter"), None, None),
            Some(Risk::Unreadable)
        );
        assert_eq!(
            op_risk(&op("key 1 space"), None, None),
            Some(Risk::Unreadable)
        );
    }

    #[test]
    fn scrolling_other_keys_and_one_word_are_never_risky() {
        assert_eq!(op_risk(&op("scroll 1 300"), None, None), None);
        assert_eq!(op_risk(&op("key 1 ctrl+s tab"), None, None), None);
        assert_eq!(op_risk(&op("type 1 hello"), None, None), None);
    }

    #[test]
    fn what_the_reader_saw_decides_when_it_saw_it() {
        let send = [Element {
            role: Role::Button,
            label: "Send".into(),
        }];
        assert_eq!(
            op_risk(&op("click 1 10 10"), Some(&send), None),
            Some(Risk::Press {
                role: Role::Button,
                label: "Send".into()
            })
        );
        assert_eq!(
            op_risk(&op("key 1 enter"), None, Some(&field("Search"))),
            None
        );
        assert_eq!(
            op_risk(&op("key 1 enter"), None, Some(&field("Message"))),
            Some(Risk::SendField {
                label: "Message".into()
            })
        );
    }
}

#[cfg(test)]
mod reader_gap_tests {
    use super::*;

    fn element(role: Role, label: &str) -> Element {
        Element {
            role,
            label: label.into(),
        }
    }

    #[test]
    fn a_click_that_only_reaches_a_container_is_unreadable() {
        // A window, pane or group under the point: the real control is unknown
        // (custom-drawn, or a web view whose tree isn't built yet).
        let window = [element(Role::Container, "Chat — Slack")];
        assert_eq!(assess(Act::Click(Some(&window))), Some(Risk::Unreadable));
        // Plain text in a container still isn't risky.
        let text = [
            element(Role::Other, "Delete"),
            element(Role::Container, "Doc"),
        ];
        assert_eq!(assess(Act::Click(Some(&text))), None);
    }

    #[test]
    fn return_in_a_field_asks_when_the_default_button_is_unknown() {
        let field = Focus {
            element: element(Role::TextField, "Card number"),
            default_unknown: true,
            ..Focus::default()
        };
        assert_eq!(assess(Act::Return(Some(&field))), Some(Risk::Unreadable));
        // Known to have no risky default: as before.
        let known = Focus {
            default_unknown: false,
            ..field.clone()
        };
        assert_eq!(assess(Act::Return(Some(&known))), None);
        // A button's own Return is judged by the button.
        let button = Focus {
            element: element(Role::Button, "Open"),
            default_unknown: true,
            ..Focus::default()
        };
        assert_eq!(assess(Act::Return(Some(&button))), None);
    }
}
