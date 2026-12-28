//! Forms that are open, and what happens with their results.
//!
//! Any part of the app can ask for values with a [`Form`] and a function that gets the
//! [`FormOutcome`]. One form is shown at a time, on top of everything else, and takes all
//! keys. Forms that open without the user's doing wait for their turn. They also ignore
//! keys at first, as those are probably meant for something else.

use super::{App, AppActionContext, AppCommand};
use crate::ui::form::{Form, FormOutcome};
use ratatui::crossterm::event::KeyEvent;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How long the user has to stop typing before an unexpected form takes keys.
const PAUSE: Duration = Duration::from_millis(500);

type OnClose =
    Box<dyn FnOnce(&mut App, FormOutcome, AppActionContext) -> Option<AppCommand> + Send>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormId(u64);

struct OpenForm {
    id: FormId,
    form: Form,
    is_unexpected: bool,
    on_close: OnClose,
}

#[derive(Default)]
pub struct FormController {
    /// The first one is shown.
    open: VecDeque<OpenForm>,
    next_id: u64,
    /// Keys before this time are ignored.
    ready_at: Option<Instant>,
}

impl FormController {
    /// Shows a form in response to something that the user did.
    pub fn open(
        &mut self,
        form: Form,
        on_close: impl FnOnce(&mut App, FormOutcome, AppActionContext) -> Option<AppCommand>
            + Send
            + 'static,
    ) -> FormId {
        let form = self.new_form(form, false, Box::new(on_close));
        let id = form.id;
        self.open.push_front(form);
        self.ready_at = None;
        id
    }

    /// Shows a form that the user doesn't expect, after those that are already open.
    pub fn open_unexpected(
        &mut self,
        form: Form,
        on_close: impl FnOnce(&mut App, FormOutcome, AppActionContext) -> Option<AppCommand>
            + Send
            + 'static,
    ) -> FormId {
        let form = self.new_form(form, true, Box::new(on_close));
        let id = form.id;
        self.open.push_back(form);
        if self.open.len() == 1 {
            self.show_next();
        }
        id
    }

    fn new_form(&mut self, form: Form, is_unexpected: bool, on_close: OnClose) -> OpenForm {
        self.next_id += 1;
        OpenForm {
            id: FormId(self.next_id),
            form,
            is_unexpected,
            on_close,
        }
    }

    fn show_next(&mut self) {
        let is_unexpected = self.open.front().is_some_and(|open| open.is_unexpected);
        self.ready_at = is_unexpected.then(|| Instant::now() + PAUSE);
    }

    /// Closes a form that has become pointless. Nobody gets a result.
    pub fn withdraw(&mut self, id: FormId) {
        let Some(position) = self.open.iter().position(|open| open.id == id) else {
            return;
        };
        self.open.remove(position);
        if position == 0 {
            self.show_next();
        }
    }

    pub fn is_open(&self) -> bool {
        !self.open.is_empty()
    }

    pub fn current(&self) -> Option<&Form> {
        self.open.front().map(|open| &open.form)
    }

    pub fn current_id(&self) -> Option<FormId> {
        self.open.front().map(|open| open.id)
    }

    pub fn current_mut(&mut self) -> Option<&mut Form> {
        self.open.front_mut().map(|open| &mut open.form)
    }

    /// The form that takes input now. Input that comes too early makes it wait longer.
    fn form_for_input(&mut self) -> Option<&mut Form> {
        let now = Instant::now();
        if self.ready_at.is_some_and(|ready_at| now < ready_at) {
            self.ready_at = Some(now + PAUSE);
            return None;
        }
        self.ready_at = None;
        self.current_mut()
    }

    /// Whether a form that is open takes keys already. If not, it waits longer.
    pub(crate) fn takes_input(&mut self) -> bool {
        self.form_for_input().is_some()
    }

    pub(crate) fn paste(&mut self, text: &str) {
        if let Some(form) = self.form_for_input() {
            form.paste(text);
        }
    }

    #[cfg(test)]
    pub(crate) fn skip_pause(&mut self) {
        self.ready_at = None;
    }
}

impl App {
    /// Passes a key to the form that is shown, and the result to whoever opened it.
    pub(crate) fn handle_form_key(
        &mut self,
        key: &KeyEvent,
        ctx: AppActionContext,
    ) -> Option<AppCommand> {
        let outcome = self.forms.form_for_input()?.handle_key(key)?;
        let closed = self.forms.open.pop_front()?;
        self.forms.show_next();
        (closed.on_close)(self, outcome, ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::form::Field;
    use crate::utils::test_utils::create_test_app;
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};

    fn press(app: &mut App, code: KeyCode) {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        app.handle_form_key(&key, AppActionContext::default());
    }

    fn report(
        name: &'static str,
    ) -> impl FnOnce(&mut App, FormOutcome, AppActionContext) -> Option<AppCommand> {
        move |app, outcome, _| {
            app.ui.status = Some(format!("{name}: {outcome:?}"));
            None
        }
    }

    fn status(app: &mut App) -> String {
        app.ui.status.take().unwrap_or_default()
    }

    #[test]
    fn unexpected_forms_wait_for_their_turn_and_for_a_pause() {
        let mut app = create_test_app();
        app.forms.open_unexpected(Form::new("one"), report("one"));
        app.forms.open_unexpected(Form::new("two"), report("two"));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.forms.current().unwrap().title(), "one");

        app.forms.skip_pause();
        press(&mut app, KeyCode::Enter);
        assert_eq!(status(&mut app), "one: Submitted([])");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.forms.current().unwrap().title(), "two");

        app.forms.open(Form::new("three"), report("three"));
        press(&mut app, KeyCode::Esc);
        assert_eq!(status(&mut app), "three: Cancelled");
        assert_eq!(app.forms.current().unwrap().title(), "two");
        app.forms.skip_pause();
        press(&mut app, KeyCode::Esc);
        assert_eq!(status(&mut app), "two: Cancelled");
        assert!(!app.forms.is_open());
    }

    #[test]
    fn withdrawn_forms_have_no_result() {
        let mut app = create_test_app();
        let one = app.forms.open_unexpected(Form::new("one"), report("one"));
        let two = app.forms.open_unexpected(Form::new("two"), report("two"));
        app.forms.withdraw(one);
        app.forms.withdraw(one);
        assert_eq!(app.forms.current().unwrap().title(), "two");
        app.forms.withdraw(two);
        assert!(!app.forms.is_open());
        assert_eq!(app.ui.status, None);
    }

    #[test]
    fn pasted_text_waits_for_the_pause_too() {
        let mut app = create_test_app();
        let form = Form::new("one").field(Field::text("t", "Text", ""));
        app.forms.open_unexpected(form, report("one"));
        app.forms.paste("secret");
        app.forms.skip_pause();
        app.forms.paste("value");
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            status(&mut app),
            r#"one: Submitted([("t", Text("value"))])"#
        );
    }
}
