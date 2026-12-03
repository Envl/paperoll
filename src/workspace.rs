use std::{collections::HashMap, ops::Range, time::Duration};

use gpui::{
    Animation, AnimationExt as _, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, Pixels, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled as _, Subscription, Window, actions, deferred, div, px,
};
use gpui_base::input::{CaretReveal, DiagnosticColors, InputEditorStyle};
use gpui_component::{
    ActiveTheme as _, ElementExt as _, Icon, IconName, IndexPath, Root, Sizable as _, Size,
    TitleBar, WindowExt as _,
    animation::ease_out_cubic,
    button::{Button, ButtonVariants as _},
    dialog::DialogButtonProps,
    h_flex,
    input::{
        Backspace, DeleteToBeginningOfLine, Editor, EditorState, Input, InputEvent, InputState,
        MoveDown, MoveUp, TextDecorationCollection,
    },
    menu::{ContextMenuExt as _, PopupMenuItem},
    notification::Notification,
    searchable_list::SearchableVec,
    select::{Select, SelectEvent, SelectState},
    v_flex,
};
use uuid::Uuid;

use crate::{
    detection::{DetectedLanguage, LanguageSelection},
    formatting::{FormatOutcome, format_snippet},
    model::{RollData, SnippetData, WorkspaceData, should_delete_snippet_on_backspace},
    persistence::WorkspaceStore,
    settings,
    shortcuts::{FORMAT, NEW_PAGE, NEW_ROLL, Shortcuts},
    tab_drag::{TabDragFinish, TabDragState},
    updater,
};

actions!(
    paperoll,
    [
        NewSnippet,
        NewRoll,
        CloseRoll,
        FormatSnippet,
        DeleteEmptySnippet,
        DeleteEmptySnippetWithCommand,
        NextRoll,
        PreviousRoll,
        MoveUpOrPreviousSnippet,
        MoveDownOrNextSnippet,
        MoveToPreviousSnippet,
        MoveToNextSnippet,
        IncreaseFontSize,
        DecreaseFontSize
    ]
);

struct FormatNotification;

const MIN_EDITOR_FONT_SIZE: f32 = 10.;
const MAX_EDITOR_FONT_SIZE: f32 = 32.;
const EDITOR_FONT_SIZE_STEP: f32 = 1.;

fn editor_style(focused: bool, block_background: gpui::Hsla, cx: &App) -> InputEditorStyle {
    let theme = cx.theme();
    let gutter_color = |color| {
        if focused {
            color
        } else {
            gpui::transparent_black()
        }
    };
    InputEditorStyle {
        // The pinned GPUI editor uses these two fields for gutter numbers;
        // document text is colored separately by the Editor element's text style.
        foreground: gutter_color(
            theme
                .highlight_theme
                .style
                .editor_active_line_number
                .unwrap_or(theme.foreground),
        ),
        muted_foreground: gutter_color(
            theme
                .highlight_theme
                .style
                .editor_line_number
                .unwrap_or(theme.muted_foreground),
        ),
        background: theme
            .highlight_theme
            .style
            .editor_background
            .unwrap_or_else(|| theme.input_background()),
        border: theme.border,
        selection: theme.selection,
        caret: theme.caret,
        diagnostics: DiagnosticColors {
            error: theme.highlight_theme.style.status.error(cx),
            warning: theme.highlight_theme.style.status.warning(cx),
            info: theme.highlight_theme.style.status.info(cx),
            hint: theme.highlight_theme.style.status.hint(cx),
        },
        highlight_styles: theme.highlight_theme.clone(),
        editor_invisible: theme.highlight_theme.style.editor_invisible,
        editor_active_line: focused
            .then_some(theme.highlight_theme.style.editor_active_line)
            .flatten(),
        editor_gutter_background: Some(block_background),
        fold_icon_renderer: None,
    }
}

enum UpdateState {
    Checking,
    Available(Box<cargo_packager_updater::Update>),
    Installing,
    Unavailable,
}

struct SnippetPage {
    id: Uuid,
    editor: Entity<EditorState>,
    language_select: Entity<SelectState<SearchableVec<SharedString>>>,
    language: DetectedLanguage,
    language_selection: LanguageSelection,
    jsonl_decorations: Option<TextDecorationCollection>,
    _editor_subscription: Subscription,
    _caret_subscription: Subscription,
    _language_subscription: Subscription,
}

struct Roll {
    id: Uuid,
    title: String,
    snippets: Vec<SnippetPage>,
}

pub struct Paperoll {
    rolls: Vec<Roll>,
    active_roll_id: Uuid,
    focused_snippet_id: Option<Uuid>,
    focused_snippet_by_roll: HashMap<Uuid, Uuid>,
    focus_handle: FocusHandle,
    pending_snippet_reveal: Option<Uuid>,
    page_scroll_handle: ScrollHandle,
    navigator_scroll_handle: ScrollHandle,
    tab_scroll_handle: ScrollHandle,
    tab_drag: TabDragState,
    #[cfg(target_os = "macos")]
    window_drag: Option<crate::window_drag::WindowDrag>,
    store: WorkspaceStore,
    persistence_enabled: bool,
    save_error: Option<SharedString>,
    update_state: UpdateState,
}

impl Paperoll {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::app_theme::sync_with_system(Some(window), cx);
        cx.observe_global::<Shortcuts>(|_, cx| cx.notify()).detach();
        cx.observe_window_appearance(window, |_, window, cx| {
            crate::app_theme::sync_with_system(Some(window), cx);
            cx.notify();
        })
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.restore_focused_editor(window, cx);
                if matches!(this.update_state, UpdateState::Unavailable) {
                    this.check_for_update(cx);
                }
            }
        })
        .detach();

        let store = WorkspaceStore::application_default();
        let (data, persistence_enabled, initial_save_error) = match store.load() {
            Ok(data) => {
                let save_error = store
                    .initialize_if_empty(&data)
                    .err()
                    .map(|error| SharedString::from(format!("Couldn’t save: {error}")));
                (data, true, save_error)
            }
            Err(error) => (
                WorkspaceData::empty(),
                false,
                Some(SharedString::from(format!("Couldn’t load files: {error}"))),
            ),
        };
        let active_roll_id = data.active_roll_id;
        let rolls: Vec<Roll> = data
            .rolls
            .into_iter()
            .map(|roll| Self::build_roll(roll, window, cx))
            .collect();
        let focused_snippet_id = rolls
            .iter()
            .find(|roll| roll.id == active_roll_id)
            .and_then(|roll| roll.snippets.first())
            .map(|snippet| snippet.id);
        let focused_snippet_by_roll = focused_snippet_id
            .map(|snippet_id| HashMap::from([(active_roll_id, snippet_id)]))
            .unwrap_or_default();

        let mut paperoll = Self {
            rolls,
            active_roll_id,
            focused_snippet_id,
            focused_snippet_by_roll,
            focus_handle: cx.focus_handle(),
            pending_snippet_reveal: None,
            page_scroll_handle: ScrollHandle::new(),
            navigator_scroll_handle: ScrollHandle::new(),
            tab_scroll_handle: ScrollHandle::new(),
            tab_drag: TabDragState::default(),
            #[cfg(target_os = "macos")]
            window_drag: None,
            store,
            persistence_enabled,
            save_error: initial_save_error,
            update_state: UpdateState::Checking,
        };

        paperoll.check_for_update(cx);

        let first_editor = paperoll
            .active_roll()
            .and_then(|roll| roll.snippets.first())
            .map(|snippet| snippet.editor.clone());
        if let Some(editor) = first_editor {
            window.defer(cx, move |window, cx| {
                editor.update(cx, |state, cx| state.focus(window, cx));
            });
        }
        paperoll
    }

    fn check_for_update(&mut self, cx: &mut Context<Self>) {
        self.update_state = UpdateState::Checking;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { updater::check() })
                .await;
            this.update(cx, |this, cx| {
                this.update_state = match result {
                    Ok(Some(update)) => UpdateState::Available(Box::new(update)),
                    Ok(None) => UpdateState::Unavailable,
                    Err(error) => {
                        eprintln!("Couldn’t check for updates: {error}");
                        UpdateState::Unavailable
                    }
                };
                cx.notify();
            })
        })
        .detach();
    }

    fn install_available_update(&mut self, cx: &mut Context<Self>) {
        let UpdateState::Available(update) =
            std::mem::replace(&mut self.update_state, UpdateState::Installing)
        else {
            return;
        };
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { updater::install_and_relaunch(*update) })
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => cx.quit(),
                    Err(error) => {
                        eprintln!("Couldn’t install update: {error}");
                        this.update_state = UpdateState::Checking;
                        this.check_for_update(cx);
                    }
                }
                cx.notify();
            })
        })
        .detach();
    }

    fn build_roll(data: RollData, window: &mut Window, cx: &mut Context<Self>) -> Roll {
        Roll {
            id: data.id,
            title: data.title,
            snippets: data
                .snippets
                .into_iter()
                .map(|snippet| Self::build_snippet(snippet, window, cx))
                .collect(),
        }
    }

    fn build_snippet(
        data: SnippetData,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SnippetPage {
        let language_selection = LanguageSelection::from_persisted(&data.language);
        let language = language_selection.resolve(&data.text);
        let mut jsonl_decorations = None;
        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language(language.highlighter_name())
                .line_number(true)
                .indent_guides(false)
                .folding(false)
                .soft_wrap(true)
                .grow_to_content(true)
                .scroll_beyond_last_line(Some(0))
                .cursor_surrounding_lines(Some(0))
                .placeholder("Write anything…")
                .default_value(data.text.clone());
            if language == DetectedLanguage::JsonLines {
                let decorations = state.create_decorations_collection(Vec::new(), cx);
                state.set_highlighter_factory(
                    crate::jsonl_highlighter::factory(decorations.clone()),
                    cx,
                );
                jsonl_decorations = Some(decorations);
                state.refresh(cx);
            }
            state
        });
        let id = data.id;
        let editor_subscription = cx.subscribe_in(
            &editor,
            window,
            move |this, editor, event: &InputEvent, window, cx| {
                this.on_snippet_event(id, editor, event, window, cx);
            },
        );
        let caret_subscription = cx.subscribe(&editor, move |this, _, event: &CaretReveal, cx| {
            if this.focused_snippet_id == Some(id) {
                this.reveal_caret(&event.row, cx);
            }
        });
        let selected_index = language_selection_index(language_selection);
        let language_select = cx.new(|cx| {
            SelectState::new(
                language_options(language),
                Some(IndexPath::new(selected_index)),
                window,
                cx,
            )
            .searchable(true)
        });
        let language_subscription = cx.subscribe_in(
            &language_select,
            window,
            move |this, _, event: &SelectEvent<SearchableVec<SharedString>>, _, cx| {
                let SelectEvent::Confirm(Some(value)) = event else {
                    return;
                };
                if let Some(selection) = language_selection_from_label(value) {
                    this.set_snippet_language(id, selection, cx);
                }
            },
        );

        SnippetPage {
            id,
            editor,
            language_select,
            language,
            language_selection,
            jsonl_decorations,
            _editor_subscription: editor_subscription,
            _caret_subscription: caret_subscription,
            _language_subscription: language_subscription,
        }
    }

    fn on_snippet_event(
        &mut self,
        snippet_id: Uuid,
        editor: &Entity<EditorState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => self.on_snippet_changed(snippet_id, editor, window, cx),
            InputEvent::Focus => {
                if let Some((_, snippet_ix)) = self.snippet_position(snippet_id) {
                    self.remember_focused_snippet(snippet_id);
                    self.navigator_scroll_handle.scroll_to_item(snippet_ix);
                }
                cx.notify();
            }
            _ => {}
        }
    }

    fn on_snippet_changed(
        &mut self,
        snippet_id: Uuid,
        editor: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = editor.read(cx).value().to_string();
        let Some((roll_ix, snippet_ix)) = self.snippet_position(snippet_id) else {
            return;
        };

        let detected = self.rolls[roll_ix].snippets[snippet_ix]
            .language_selection
            .resolve(&text);
        let snippet = &mut self.rolls[roll_ix].snippets[snippet_ix];
        if snippet.language != detected {
            snippet.language = detected;
            let selection = snippet.language_selection;
            snippet.language_select.update(cx, |select, cx| {
                select.set_items(language_options(detected), window, cx);
                select.set_selected_index(
                    Some(IndexPath::new(language_selection_index(selection))),
                    window,
                    cx,
                );
            });
            let decorations = editor.update(cx, |state, cx| {
                let decorations = if detected == DetectedLanguage::JsonLines {
                    let decorations = state.create_decorations_collection(Vec::new(), cx);
                    state.set_highlighter_factory(
                        crate::jsonl_highlighter::factory(decorations.clone()),
                        cx,
                    );
                    Some(decorations)
                } else {
                    None
                };
                state.set_highlighter(detected.highlighter_name(), cx);
                state.refresh(cx);
                decorations
            });
            if detected == DetectedLanguage::JsonLines {
                snippet.jsonl_decorations = decorations;
            } else if let Some(decorations) = snippet.jsonl_decorations.take() {
                decorations.clear(cx);
            }
        }

        let save_result = self.persistence_enabled.then(|| {
            let roll = &self.rolls[roll_ix];
            let snippet = &roll.snippets[snippet_ix];
            self.store.save_snippet(
                roll_ix,
                &roll.title,
                snippet_ix,
                snippet.language_selection,
                &text,
            )
        });
        if let Some(save_result) = save_result {
            self.save_error = save_result
                .err()
                .map(|error| SharedString::from(format!("Couldn’t save: {error}")));
        }
        cx.notify();
    }

    fn on_delete_empty_snippet(
        &mut self,
        _: &DeleteEmptySnippet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.remove_focused_empty_snippet(window, cx) {
            window.dispatch_action(Box::new(Backspace), cx);
        }
    }

    fn on_delete_empty_snippet_with_command(
        &mut self,
        _: &DeleteEmptySnippetWithCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.remove_focused_empty_snippet(window, cx) {
            window.dispatch_action(Box::new(DeleteToBeginningOfLine), cx);
        }
    }

    fn remove_focused_empty_snippet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let position = self
            .focused_snippet_id
            .and_then(|snippet_id| self.snippet_position(snippet_id));
        let should_delete = position.is_some_and(|(roll_ix, snippet_ix)| {
            let roll = &self.rolls[roll_ix];
            let text = roll.snippets[snippet_ix].editor.read(cx).value();
            should_delete_snippet_on_backspace(&text, roll.snippets.len())
        });

        if let Some((roll_ix, snippet_ix)) = position.filter(|_| should_delete) {
            let snippet_id = self.rolls[roll_ix].snippets[snippet_ix].id;
            self.remove_snippet(snippet_id, window, cx);
            true
        } else {
            false
        }
    }

    fn remove_snippet(&mut self, snippet_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some((roll_ix, snippet_ix)) = self.snippet_position(snippet_id) else {
            return;
        };
        if self.rolls[roll_ix].snippets.len() <= 1 {
            return;
        }

        self.rolls[roll_ix].snippets.remove(snippet_ix);
        let focus_ix = snippet_ix
            .saturating_sub(1)
            .min(self.rolls[roll_ix].snippets.len() - 1);
        let focused_snippet_id = self.rolls[roll_ix].snippets[focus_ix].id;
        self.navigate_to_snippet(focused_snippet_id, window, cx);
        self.save(cx);
        cx.notify();
    }

    fn add_snippet_below_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(roll_ix) = self.active_roll_ix() else {
            return;
        };
        let insertion_ix = self
            .focused_snippet_id
            .and_then(|id| {
                self.rolls[roll_ix]
                    .snippets
                    .iter()
                    .position(|snippet| snippet.id == id)
            })
            .map_or(self.rolls[roll_ix].snippets.len(), |ix| ix + 1);
        let snippet = Self::build_snippet(SnippetData::empty(), window, cx);
        let id = snippet.id;
        self.rolls[roll_ix].snippets.insert(insertion_ix, snippet);
        self.navigate_to_snippet(id, window, cx);
        self.save(cx);
        cx.notify();
    }

    fn add_roll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let data = RollData::empty(next_roll_number(
            self.rolls.iter().map(|roll| roll.title.as_str()),
        ));
        let roll = Self::build_roll(data, window, cx);
        self.active_roll_id = roll.id;
        let focused_snippet_id = roll.snippets[0].id;
        self.rolls.push(roll);
        self.navigate_to_snippet(focused_snippet_id, window, cx);
        self.save(cx);
        cx.notify();
    }

    fn close_roll(&mut self, roll_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(roll_ix) = self.rolls.iter().position(|roll| roll.id == roll_id) else {
            return;
        };

        self.rolls.remove(roll_ix);
        self.focused_snippet_by_roll.remove(&roll_id);
        if self.rolls.is_empty() {
            self.rolls
                .push(Self::build_roll(RollData::empty(1), window, cx));
        }
        let active_ix = roll_ix.min(self.rolls.len() - 1);
        self.active_roll_id = self.rolls[active_ix].id;
        let remembered_snippet_id = self
            .focused_snippet_by_roll
            .get(&self.active_roll_id)
            .copied();
        let focus_ix = remembered_snippet_id
            .and_then(|id| {
                self.rolls[active_ix]
                    .snippets
                    .iter()
                    .position(|snippet| snippet.id == id)
            })
            .unwrap_or(0);
        let focused_snippet_id = self.rolls[active_ix].snippets[focus_ix].id;
        self.navigate_to_snippet(focused_snippet_id, window, cx);
        self.save(cx);
        cx.notify();
    }

    fn request_close_roll(&mut self, roll_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(title) = self
            .rolls
            .iter()
            .find(|roll| roll.id == roll_id)
            .map(|roll| roll.title.clone())
        else {
            return;
        };
        let owner = cx.weak_entity();

        window.open_dialog(cx, move |dialog, _, _| {
            let cancel = Button::new("cancel-close-roll")
                .label("Cancel")
                .on_click(|_, window, cx| window.close_dialog(cx));
            let confirm_owner = owner.clone();
            let confirm = Button::new("confirm-close-roll")
                .label("Close roll")
                .danger()
                .on_click(move |_, window, cx| {
                    _ = confirm_owner.update(cx, |this, cx| {
                        this.close_roll(roll_id, window, cx);
                    });
                    window.close_dialog(cx);
                });

            dialog
                .title(format!("Close {title}?"))
                .child("The roll will be removed from this workspace. This cannot be undone.")
                .footer(h_flex().justify_end().gap_2().child(cancel).child(confirm))
                .on_ok({
                    let owner = owner.clone();
                    move |_, window, cx| {
                        _ = owner.update(cx, |this, cx| {
                            this.close_roll(roll_id, window, cx);
                        });
                        true
                    }
                })
        });
    }

    fn rename_roll(&mut self, roll_id: Uuid, title: &str, cx: &mut Context<Self>) -> bool {
        let title = title.trim();
        if title.is_empty() {
            return false;
        }

        let Some(roll) = self.rolls.iter_mut().find(|roll| roll.id == roll_id) else {
            return true;
        };
        if roll.title == title {
            return true;
        }

        roll.title = title.to_string();
        self.save(cx);
        cx.notify();
        true
    }

    fn request_rename_roll(&mut self, roll_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(title) = self
            .rolls
            .iter()
            .find(|roll| roll.id == roll_id)
            .map(|roll| roll.title.clone())
        else {
            return;
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        let focus_input = input.clone();
        let owner = cx.weak_entity();

        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("Rename roll")
                .child(Input::new(&input).w_full())
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Rename")
                        .cancel_text("Cancel")
                        .show_cancel(true),
                )
                .on_ok({
                    let input = input.clone();
                    let owner = owner.clone();
                    move |_, _, cx| {
                        let title = input.read(cx).value();
                        owner
                            .update(cx, |this, cx| this.rename_roll(roll_id, &title, cx))
                            .unwrap_or(true)
                    }
                })
        });
        window.defer(cx, move |window, cx| {
            focus_input.update(cx, |state, cx| {
                state.focus(window, cx);
                state.select_all(window, cx);
            });
        });
    }

    fn select_roll(&mut self, roll_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_roll_id == roll_id {
            return;
        }
        self.active_roll_id = roll_id;
        let remembered_snippet_id = self.focused_snippet_by_roll.get(&roll_id).copied();
        let target = self.active_roll().and_then(|roll| {
            let snippet_ix = remembered_snippet_id
                .and_then(|id| roll.snippets.iter().position(|snippet| snippet.id == id))
                .unwrap_or(0);
            roll.snippets.get(snippet_ix).map(|snippet| snippet.id)
        });
        if let Some(id) = target {
            self.navigate_to_snippet(id, window, cx);
        }
        cx.notify();
    }

    fn select_relative_roll(
        &mut self,
        direction: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active_ix) = self
            .rolls
            .iter()
            .position(|roll| roll.id == self.active_roll_id)
        else {
            return;
        };
        if self.rolls.len() < 2 {
            return;
        }

        let next_ix = (active_ix as isize + direction).rem_euclid(self.rolls.len() as isize);
        let roll_id = self.rolls[next_ix as usize].id;
        self.select_roll(roll_id, window, cx);
    }

    fn on_next_roll(&mut self, _: &NextRoll, window: &mut Window, cx: &mut Context<Self>) {
        self.select_relative_roll(1, window, cx);
    }

    fn on_previous_roll(&mut self, _: &PreviousRoll, window: &mut Window, cx: &mut Context<Self>) {
        self.select_relative_roll(-1, window, cx);
    }

    fn focused_editor(&self) -> Option<Entity<EditorState>> {
        let snippet_id = self
            .focused_snippet_by_roll
            .get(&self.active_roll_id)
            .copied()
            .or(self.focused_snippet_id)?;
        let (roll_ix, snippet_ix) = self.snippet_position(snippet_id)?;
        if self.rolls[roll_ix].id != self.active_roll_id {
            return None;
        }
        Some(self.rolls[roll_ix].snippets[snippet_ix].editor.clone())
    }

    fn remember_focused_snippet(&mut self, snippet_id: Uuid) {
        let Some((roll_ix, _)) = self.snippet_position(snippet_id) else {
            return;
        };
        self.focused_snippet_id = Some(snippet_id);
        self.focused_snippet_by_roll
            .insert(self.rolls[roll_ix].id, snippet_id);
    }

    fn restore_focused_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.focused_editor() else {
            return;
        };
        window.defer(cx, move |window, cx| {
            editor.update(cx, |state, cx| state.focus(window, cx));
        });
    }

    fn focus_adjacent_snippet(
        &mut self,
        direction: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((roll_ix, snippet_ix)) = self
            .focused_snippet_id
            .and_then(|snippet_id| self.snippet_position(snippet_id))
        else {
            return;
        };
        if self.rolls[roll_ix].id != self.active_roll_id {
            return;
        }

        let target_ix = snippet_ix as isize + direction;
        if !(0..self.rolls[roll_ix].snippets.len() as isize).contains(&target_ix) {
            return;
        }

        let snippet = &self.rolls[roll_ix].snippets[target_ix as usize];
        let snippet_id = snippet.id;
        let editor = snippet.editor.clone();
        self.navigate_to_snippet(snippet_id, window, cx);
        // Keyboard navigation reveals the destination caret through the editor's layout event.
        self.pending_snippet_reveal = None;
        editor.update(cx, |state, cx| {
            let offset = if direction < 0 { state.text().len() } else { 0 };
            state.set_selected_range(offset..offset, cx);
        });
    }

    fn defer_adjacent_snippet_if_unchanged(
        &mut self,
        snippet_id: Uuid,
        editor: Entity<EditorState>,
        before: (usize, Range<usize>),
        direction: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.defer_in(window, move |this, window, cx| {
            if this.focused_snippet_id != Some(snippet_id) {
                return;
            }
            let unchanged = {
                let state = editor.read(cx);
                state.cursor() == before.0 && state.selected_range() == before.1
            };
            if unchanged {
                this.focus_adjacent_snippet(direction, window, cx);
            }
        });
    }

    fn on_move_up_or_previous_snippet(
        &mut self,
        _: &MoveUpOrPreviousSnippet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.focused_editor() else {
            return;
        };
        let Some(snippet_id) = self.focused_snippet_id else {
            return;
        };
        let before = {
            let state = editor.read(cx);
            (state.cursor(), state.selected_range())
        };
        window.dispatch_action(Box::new(MoveUp), cx);
        self.defer_adjacent_snippet_if_unchanged(snippet_id, editor, before, -1, window, cx);
    }

    fn on_move_down_or_next_snippet(
        &mut self,
        _: &MoveDownOrNextSnippet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.focused_editor() else {
            return;
        };
        let Some(snippet_id) = self.focused_snippet_id else {
            return;
        };
        let before = {
            let state = editor.read(cx);
            (state.cursor(), state.selected_range())
        };
        window.dispatch_action(Box::new(MoveDown), cx);
        self.defer_adjacent_snippet_if_unchanged(snippet_id, editor, before, 1, window, cx);
    }

    fn adjust_editor_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        let current = gpui_component::Theme::global(cx).mono_font_size.as_f32();
        let next = (current + delta).clamp(MIN_EDITOR_FONT_SIZE, MAX_EDITOR_FONT_SIZE);
        if next == current {
            return;
        }

        gpui_component::Theme::global_mut(cx).mono_font_size = px(next);
        for roll in &self.rolls {
            for snippet in &roll.snippets {
                snippet.editor.update(cx, |_, cx| cx.notify());
            }
        }
        cx.notify();
    }

    fn on_increase_font_size(
        &mut self,
        _: &IncreaseFontSize,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.adjust_editor_font_size(EDITOR_FONT_SIZE_STEP, cx);
    }

    fn on_decrease_font_size(
        &mut self,
        _: &DecreaseFontSize,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.adjust_editor_font_size(-EDITOR_FONT_SIZE_STEP, cx);
    }

    fn navigate_to_snippet(
        &mut self,
        snippet_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((roll_ix, snippet_ix)) = self.snippet_position(snippet_id) else {
            return;
        };
        if self.rolls[roll_ix].id != self.active_roll_id {
            return;
        }

        self.remember_focused_snippet(snippet_id);
        self.pending_snippet_reveal = Some(snippet_id);
        self.navigator_scroll_handle.scroll_to_item(snippet_ix);
        let editor = self.rolls[roll_ix].snippets[snippet_ix].editor.clone();
        editor.update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    fn set_snippet_language(
        &mut self,
        snippet_id: Uuid,
        selection: LanguageSelection,
        cx: &mut Context<Self>,
    ) {
        let Some((roll_ix, snippet_ix)) = self.snippet_position(snippet_id) else {
            return;
        };
        let snippet = &mut self.rolls[roll_ix].snippets[snippet_ix];
        let text = snippet.editor.read(cx).value().to_string();
        let language = selection.resolve(&text);
        snippet.language_selection = selection;
        snippet.language = language;
        let decorations = snippet.editor.update(cx, |state, cx| {
            let decorations = if language == DetectedLanguage::JsonLines {
                let decorations = state.create_decorations_collection(Vec::new(), cx);
                state.set_highlighter_factory(
                    crate::jsonl_highlighter::factory(decorations.clone()),
                    cx,
                );
                Some(decorations)
            } else {
                None
            };
            state.set_highlighter(language.highlighter_name(), cx);
            state.refresh(cx);
            decorations
        });
        if language == DetectedLanguage::JsonLines {
            snippet.jsonl_decorations = decorations;
        } else if let Some(decorations) = snippet.jsonl_decorations.take() {
            decorations.clear(cx);
        }
        self.save(cx);
        cx.notify();
    }

    fn begin_tab_drag(&mut self, roll_id: Uuid, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let canonical = self.rolls.iter().map(|roll| roll.id).collect();
        self.tab_drag.begin(roll_id, event.position.x, canonical);
        cx.stop_propagation();
    }

    fn update_title_bar_drag(
        &mut self,
        event: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "macos")]
        if let Some(drag) = &self.window_drag {
            if event.pressed_button == Some(MouseButton::Left) {
                drag.move_to_pointer();
                cx.stop_propagation();
                return;
            }
            self.window_drag = None;
        }
        if self.tab_drag.update(event.position.x) {
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn finish_tab_drag(&mut self, _: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            self.window_drag = None;
        }
        let Some(result) = self.tab_drag.finish() else {
            return;
        };
        cx.stop_propagation();

        match result {
            TabDragFinish::Click(roll_id) => self.select_roll(roll_id, window, cx),
            TabDragFinish::Reorder(order) => {
                let mut rolls_by_id: HashMap<_, _> = std::mem::take(&mut self.rolls)
                    .into_iter()
                    .map(|roll| (roll.id, roll))
                    .collect();
                self.rolls = order
                    .into_iter()
                    .filter_map(|id| rolls_by_id.remove(&id))
                    .collect();
                self.save(cx);
                cx.notify();
            }
        }
    }

    fn reveal_snippet(&self, snippet_id: Uuid, cx: &mut Context<Self>) {
        if self.focused_snippet_id != Some(snippet_id) {
            return;
        }
        let Some((roll_ix, snippet_ix)) = self.snippet_position(snippet_id) else {
            return;
        };
        let scroll = &self.page_scroll_handle;
        let Some(block) = scroll.bounds_for_item(snippet_ix) else {
            return;
        };
        let editor = self.rolls[roll_ix].snippets[snippet_ix].editor.read(cx);
        let Some(line_height) = editor.line_height() else {
            return;
        };
        let viewport = scroll.bounds();
        let offset = scroll.offset();
        // GPUI stores child bounds before applying the scroll offset. The
        // editor's text rows are already measured in window coordinates.
        let text = editor.input_bounds();
        let delta = snippet_reveal_delta(
            viewport.top()..viewport.bottom(),
            block.top() + offset.y..block.bottom() + offset.y,
            text.top()..text.bottom(),
            line_height,
        );
        self.scroll_pages_by(delta, cx);
    }

    fn reveal_caret(&self, row: &Range<Pixels>, cx: &mut Context<Self>) {
        let viewport = self.page_scroll_handle.bounds();
        self.scroll_pages_by(
            caret_reveal_delta(viewport.top()..viewport.bottom(), row),
            cx,
        );
    }

    fn scroll_pages_by(&self, delta: Pixels, cx: &mut Context<Self>) {
        if delta == px(0.) {
            return;
        }
        let scroll = &self.page_scroll_handle;
        let offset = scroll.offset();
        let y = (offset.y + delta).clamp(-scroll.max_offset().y, px(0.));
        if y != offset.y {
            scroll.set_offset(gpui::point(offset.x, y));
            cx.notify();
        }
    }

    fn on_new_snippet(&mut self, _: &NewSnippet, window: &mut Window, cx: &mut Context<Self>) {
        self.add_snippet_below_focused(window, cx);
    }

    fn on_new_roll(&mut self, _: &NewRoll, window: &mut Window, cx: &mut Context<Self>) {
        self.add_roll(window, cx);
    }

    fn on_close_roll(&mut self, _: &CloseRoll, window: &mut Window, cx: &mut Context<Self>) {
        self.request_close_roll(self.active_roll_id, window, cx);
    }

    fn on_format_snippet(
        &mut self,
        _: &FormatSnippet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(snippet_id) = self.focused_snippet_id else {
            return;
        };
        let Some((roll_ix, snippet_ix)) = self.snippet_position(snippet_id) else {
            return;
        };
        if self.rolls[roll_ix].id != self.active_roll_id {
            return;
        }

        let snippet = &self.rolls[roll_ix].snippets[snippet_ix];
        let editor = snippet.editor.clone();
        let language = snippet.language;
        let text = editor.read(cx).value().to_string();
        let cursor = editor.read(cx).cursor();

        match format_snippet(&text, language) {
            Ok(FormatOutcome::Formatted(formatted)) => {
                let mapped_cursor = remap_cursor(&text, &formatted, cursor);
                editor.update(cx, |state, cx| {
                    state.replace_all(formatted, window, cx);
                    state.set_selected_range(mapped_cursor..mapped_cursor, cx);
                    state.focus(window, cx);
                });
                window.push_notification(
                    Notification::success(format!("Formatted {} snippet", language.label()))
                        .id::<FormatNotification>(),
                    cx,
                );
            }
            Ok(FormatOutcome::Unchanged) => {
                window.push_notification(
                    Notification::info(format!(
                        "{} snippet is already formatted",
                        language.label()
                    ))
                    .id::<FormatNotification>(),
                    cx,
                );
            }
            Ok(FormatOutcome::Unsupported) => {
                window.push_notification(
                    Notification::warning(format!(
                        "No formatter available for {} snippets",
                        language.label()
                    ))
                    .id::<FormatNotification>(),
                    cx,
                );
            }
            Err(error) => {
                window.push_notification(
                    Notification::error(format!(
                        "Couldn’t format {}: {}",
                        language.label(),
                        concise_format_error(&error)
                    ))
                    .id::<FormatNotification>(),
                    cx,
                );
            }
        }
    }

    fn active_roll_ix(&self) -> Option<usize> {
        self.rolls
            .iter()
            .position(|roll| roll.id == self.active_roll_id)
    }

    fn active_roll(&self) -> Option<&Roll> {
        self.active_roll_ix().map(|ix| &self.rolls[ix])
    }

    fn snippet_position(&self, snippet_id: Uuid) -> Option<(usize, usize)> {
        self.rolls.iter().enumerate().find_map(|(roll_ix, roll)| {
            roll.snippets
                .iter()
                .position(|snippet| snippet.id == snippet_id)
                .map(|snippet_ix| (roll_ix, snippet_ix))
        })
    }

    fn snapshot(&self, cx: &App) -> WorkspaceData {
        WorkspaceData {
            active_roll_id: self.active_roll_id,
            rolls: self
                .rolls
                .iter()
                .map(|roll| RollData {
                    id: roll.id,
                    title: roll.title.clone(),
                    snippets: roll
                        .snippets
                        .iter()
                        .map(|snippet| SnippetData {
                            id: snippet.id,
                            text: snippet.editor.read(cx).value().to_string(),
                            language: snippet.language_selection.persisted().to_string(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    fn save(&mut self, cx: &App) {
        if !self.persistence_enabled {
            return;
        }
        self.save_error = self
            .store
            .save(&self.snapshot(cx))
            .err()
            .map(|error| SharedString::from(format!("Couldn’t save: {error}")));
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let order = self.tab_drag.order(self.rolls.iter().map(|roll| roll.id));
        let tabs = order.into_iter().filter_map(|roll_id| {
            let roll = self.rolls.iter().find(|roll| roll.id == roll_id)?;
            let title = roll.title.clone();
            let selected = roll_id == self.active_roll_id;
            let drag_offset = self.tab_drag.drag_offset(roll_id);
            let settling = self.tab_drag.settling_offset(roll_id);
            let measuring_view = view.clone();
            let rename_view = view.clone();

            let visual = h_flex()
                .relative()
                .h_full()
                .flex_none()
                .border_b_2()
                .border_color(if selected {
                    cx.theme().primary
                } else {
                    gpui::transparent_black()
                })
                .bg(if selected {
                    cx.theme().background
                } else {
                    *cx.theme().tokens.tab_bar
                })
                .text_color(if selected {
                    cx.theme().foreground
                } else {
                    cx.theme().muted_foreground
                })
                .child(
                    h_flex()
                        .id(format!("tab-label-{roll_id}"))
                        .h_full()
                        .px_3()
                        .gap_2()
                        .cursor_grab()
                        .child(div().size_1_5().rounded_full().bg(cx.theme().primary))
                        .child(title.clone())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                if event.click_count == 2 {
                                    cx.stop_propagation();
                                    this.request_rename_roll(roll_id, window, cx);
                                } else {
                                    this.begin_tab_drag(roll_id, event, cx);
                                }
                            }),
                        )
                        .context_menu(move |menu, window, _| {
                            menu.item(PopupMenuItem::new("Rename…").on_click(window.listener_for(
                                &rename_view,
                                move |this, _, window, cx| {
                                    this.request_rename_roll(roll_id, window, cx);
                                },
                            )))
                        }),
                )
                .child(
                    Button::new(format!("close-roll-{roll_id}"))
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(IconName::Close))
                        .tooltip_with_action("Close roll", &CloseRoll, None)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.request_close_roll(roll_id, window, cx);
                        })),
                );

            let visual = if let Some(offset) = drag_offset {
                // A translated tab can overlap siblings that appear later in layout order.
                // Paint the dragged tab after the regular tab row so it always stays on top.
                deferred(visual.left(offset).shadow_md()).into_any_element()
            } else if let Some((offset, epoch)) = settling {
                visual
                    .with_animation(
                        format!("settle-tab-{roll_id}-{epoch}"),
                        Animation::new(Duration::from_millis(160)).with_easing(ease_out_cubic),
                        move |this, delta| this.left(offset * (1. - delta)),
                    )
                    .into_any_element()
            } else {
                visual.into_any_element()
            };

            Some(
                h_flex()
                    .id(format!("tab-slot-{roll_id}"))
                    .h_full()
                    .flex_none()
                    .on_prepaint(move |bounds, _, cx| {
                        measuring_view.update(cx, |this, _| {
                            this.tab_drag.record_frame(roll_id, bounds);
                        });
                    })
                    .child(visual),
            )
        });

        let drag_area = div()
            .id("window-drag-area")
            .flex_1()
            .min_w(px(32.))
            .h_full();
        #[cfg(target_os = "macos")]
        let drag_area = drag_area.on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                if event.click_count == 2 {
                    window.titlebar_double_click();
                } else {
                    this.window_drag = crate::window_drag::WindowDrag::begin(window);
                }
                cx.stop_propagation();
            }),
        );

        h_flex()
            .size_full()
            .min_w_0()
            .child(
                div()
                    .id("paperoll-tabs")
                    .flex_initial()
                    .min_w_0()
                    .h_full()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll_handle)
                    .child(h_flex().h_full().children(tabs)),
            )
            .child(drag_area)
            .child(
                Button::new("new-roll")
                    .small()
                    .ghost()
                    .icon(IconName::Plus)
                    .tooltip_with_action("New roll", &NewRoll, None)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.add_roll(window, cx);
                    })),
            )
            .child(
                Button::new("open-settings")
                    .small()
                    .ghost()
                    .mr_2()
                    .icon(IconName::Settings)
                    .accessibility_label("Settings")
                    .tooltip_with_action("Settings", &settings::OpenSettings, None)
                    .on_click(|_, window, cx| window.defer(cx, |_, cx| settings::open(cx))),
            )
    }

    fn render_navigator(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let items = self.active_roll().into_iter().flat_map(|roll| {
            roll.snippets.iter().enumerate().map(|(ix, snippet)| {
                let snippet_id = snippet.id;
                let active = self.focused_snippet_id == Some(snippet_id);
                h_flex()
                    .id(format!("navigate-snippet-{snippet_id}"))
                    .h_9()
                    .w_full()
                    .px_3()
                    .gap_2()
                    .cursor_pointer()
                    .bg(if active {
                        *cx.theme().tokens.secondary
                    } else {
                        gpui::transparent_black()
                    })
                    .hover(|this| this.bg(cx.theme().tokens.secondary_hover))
                    .child(
                        div()
                            .size_2()
                            .rounded_full()
                            .border_1()
                            .border_color(if active {
                                cx.theme().primary
                            } else {
                                cx.theme().border
                            })
                            .bg(if active {
                                cx.theme().primary
                            } else {
                                gpui::transparent_black()
                            }),
                    )
                    .child(format!("{:03}", ix + 1))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.navigate_to_snippet(snippet_id, window, cx);
                    }))
            })
        });

        v_flex()
            .id("snippet-navigator")
            .w_20()
            .h_full()
            .flex_none()
            .overflow_y_scroll()
            .track_scroll(&self.navigator_scroll_handle)
            .border_r_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .children(items)
    }

    fn render_pages(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let snippets = self.active_roll().into_iter().flat_map(|roll| {
            roll.snippets.iter().enumerate().map(|(ix, snippet)| {
                let focused = self.focused_snippet_id == Some(snippet.id);
                let language = snippet.language;
                let alternate_background = cx.theme().background.blend(
                    cx.theme()
                        .foreground
                        .opacity(if cx.theme().is_dark() { 0.055 } else { 0.035 }),
                );
                let block_background = if ix % 2 == 0 {
                    cx.theme().background
                } else {
                    alternate_background
                };
                let block_padding_bottom = if language == DetectedLanguage::Markdown {
                    px(0.)
                } else {
                    px(4.)
                };
                let block_editor = snippet.editor.clone();
                let style_editor = snippet.editor.clone();

                v_flex()
                    .id(format!("snippet-page-{}", snippet.id))
                    .relative()
                    .w_full()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(block_background)
                    .pt(px(4.))
                    .pb(block_padding_bottom)
                    .cursor_text()
                    .on_prepaint(move |_, _, cx| {
                        let style = editor_style(focused, block_background, cx);
                        style_editor.update(cx, |state, _| state.set_editor_style(style));
                    })
                    .on_click(move |_, window, cx| {
                        block_editor.update(cx, |state, cx| state.focus(window, cx));
                    })
                    .child(
                        div()
                            .absolute()
                            .left(px(5.))
                            .top(px(9.))
                            .w(px(6.))
                            .h(px(6.))
                            .rounded_full()
                            .bg(if focused {
                                cx.theme().primary
                            } else {
                                gpui::transparent_black()
                            }),
                    )
                    .child({
                        let header = h_flex()
                            .mb(-px(6.))
                            .pl(px(12.))
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                div().w_auto().flex_none().child(
                                    Select::new(&snippet.language_select)
                                        .xsmall()
                                        .h(px(16.))
                                        .py_0()
                                        .text_size(px(10.))
                                        .appearance(false)
                                        .text_color(cx.theme().muted_foreground.opacity(0.6))
                                        .accessibility_label("Highlight language")
                                        .search_placeholder("Search languages…")
                                        .menu_width(px(210.))
                                        .menu_max_h(px(420.)),
                                ),
                            );
                        if focused { header } else { header.invisible() }
                    })
                    .child(
                        div().key_context("SnippetEditor").child(
                            Editor::new(&snippet.editor)
                                .pt_0()
                                .ml(-Size::Medium.input_px())
                                .appearance(false)
                                .bordered(false)
                                .aria_label(format!("Page {} editor", ix + 1)),
                        ),
                    )
            })
        });

        div()
            .id("paperoll-pages")
            .h_full()
            .min_h_0()
            .min_w_0()
            .flex_1()
            .overflow_y_scroll()
            .track_scroll(&self.page_scroll_handle)
            .bg(cx.theme().background)
            .children(snippets)
    }

    fn render_snippets(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .min_h_0()
            .flex_1()
            .items_start()
            .child(self.render_navigator(cx))
            .child(self.render_pages(cx))
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let page_count = self.active_roll().map_or(0, |roll| roll.snippets.len());
        let status = self.save_error.as_ref().map_or_else(
            || format!("{page_count} pages"),
            |error| format!("{page_count} pages · {error}"),
        );
        let update_label = match &self.update_state {
            UpdateState::Available(update) => Some(format!("Update to {}", update.version)),
            _ => None,
        };
        let shortcuts = h_flex()
            .gap_3()
            .children(update_label.map(|label| {
                Button::new("install-update")
                    .label(label)
                    .small()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.install_available_update(cx);
                    }))
            }))
            .child(div().truncate().child(format!(
                "{} Format snippet   {} New page   {} New roll",
                FORMAT.hint(cx),
                NEW_PAGE.hint(cx),
                NEW_ROLL.hint(cx),
            )));

        h_flex()
            .w_full()
            .flex_none()
            .px_4()
            .py_2()
            .justify_between()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .text_xs()
            .text_color(if self.save_error.is_some() {
                cx.theme().danger
            } else {
                cx.theme().muted_foreground
            })
            .child(status)
            .child(shortcuts)
    }
}

fn caret_reveal_delta(viewport: Range<Pixels>, row: &Range<Pixels>) -> Pixels {
    let visible_height = (row.end - row.start).min(viewport.end - viewport.start);
    if row.start < viewport.start {
        viewport.start - row.start
    } else {
        (viewport.end - row.start - visible_height).min(px(0.))
    }
}

/// Move only wholly offscreen blocks, revealing up to three visual rows at the near edge.
fn snippet_reveal_delta(
    viewport: Range<Pixels>,
    block: Range<Pixels>,
    text: Range<Pixels>,
    line_height: Pixels,
) -> Pixels {
    let reveal = (line_height * 3.)
        .min(text.end - text.start)
        .min(viewport.end - viewport.start);
    if block.start >= viewport.end {
        viewport.end - (text.start + reveal)
    } else if block.end <= viewport.start {
        viewport.start - (text.end - reveal)
    } else {
        px(0.)
    }
}

fn language_options(detected: DetectedLanguage) -> SearchableVec<SharedString> {
    let mut options = Vec::with_capacity(DetectedLanguage::ALL.len() + 1);
    options.push(SharedString::from(format!("Auto · {}", detected.label())));
    options.extend(
        DetectedLanguage::ALL
            .into_iter()
            .map(|language| SharedString::from(language.label())),
    );
    SearchableVec::new(options)
}

fn language_selection_index(selection: LanguageSelection) -> usize {
    match selection {
        LanguageSelection::Auto => 0,
        LanguageSelection::Explicit(selected) => DetectedLanguage::ALL
            .iter()
            .position(|language| *language == selected)
            .map_or(0, |index| index + 1),
    }
}

fn language_selection_from_label(label: &str) -> Option<LanguageSelection> {
    if label.starts_with("Auto · ") {
        return Some(LanguageSelection::Auto);
    }
    DetectedLanguage::ALL
        .into_iter()
        .find(|language| language.label() == label)
        .map(LanguageSelection::Explicit)
}

fn remap_cursor(before: &str, after: &str, cursor: usize) -> usize {
    let cursor = cursor.min(before.len());
    if cursor == 0 || after.is_empty() {
        return 0;
    }
    if cursor == before.len() {
        return after.len();
    }

    let mut prefix = before
        .bytes()
        .zip(after.bytes())
        .take_while(|(left, right)| left == right)
        .count();
    while !before.is_char_boundary(prefix) || !after.is_char_boundary(prefix) {
        prefix -= 1;
    }
    if cursor <= prefix {
        return cursor;
    }

    let before_suffix_end = if before.ends_with('\n') && !after.ends_with('\n') {
        before.len() - 1
    } else {
        before.len()
    };
    let after_suffix_end = if after.ends_with('\n') && !before.ends_with('\n') {
        after.len() - 1
    } else {
        after.len()
    };
    let max_suffix = (before_suffix_end - prefix).min(after_suffix_end - prefix);
    let mut suffix = before[..before_suffix_end]
        .bytes()
        .rev()
        .zip(after[..after_suffix_end].bytes().rev())
        .take(max_suffix)
        .take_while(|(left, right)| left == right)
        .count();
    while !before.is_char_boundary(before_suffix_end - suffix)
        || !after.is_char_boundary(after_suffix_end - suffix)
    {
        suffix -= 1;
    }

    let unchanged_suffix_start = before_suffix_end - suffix;
    if cursor >= unchanged_suffix_start {
        return after_suffix_end - (before_suffix_end - cursor);
    }

    let before_middle_len = unchanged_suffix_start - prefix;
    let after_middle_len = after_suffix_end - suffix - prefix;
    let middle_offset = cursor - prefix;
    let mut mapped = prefix + middle_offset * after_middle_len / before_middle_len.max(1);
    while !after.is_char_boundary(mapped) {
        mapped -= 1;
    }
    mapped
}

fn concise_format_error(error: &str) -> String {
    let first_line = error
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("invalid syntax")
        .trim();
    let mut concise: String = first_line.chars().take(160).collect();
    if first_line.chars().count() > 160 {
        concise.push('…');
    }
    concise
}

fn next_roll_number<'a>(titles: impl IntoIterator<Item = &'a str>) -> usize {
    let titles = titles.into_iter().collect::<Vec<_>>();
    let mut candidate = titles
        .last()
        .and_then(|title| title.strip_prefix("Roll "))
        .and_then(|number| number.parse::<usize>().ok())
        .map_or(titles.len() + 1, |number| number + 1);

    while titles
        .iter()
        .any(|title| *title == format!("Roll {candidate}"))
    {
        candidate += 1;
    }
    candidate
}

impl Focusable for Paperoll {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Paperoll {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Run after this frame paints: insertions, roll switches and soft wraps
        // can all change the target's bounds in the activation frame.
        if let Some(id) = self.pending_snippet_reveal.take() {
            cx.defer_in(window, move |this, _, cx| this.reveal_snippet(id, cx));
        }
        v_flex()
            .key_context("Paperoll")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_new_snippet))
            .on_action(cx.listener(Self::on_new_roll))
            .on_action(cx.listener(Self::on_close_roll))
            .on_action(cx.listener(Self::on_format_snippet))
            .on_action(cx.listener(Self::on_delete_empty_snippet))
            .on_action(cx.listener(Self::on_delete_empty_snippet_with_command))
            .on_action(cx.listener(Self::on_next_roll))
            .on_action(cx.listener(Self::on_previous_roll))
            .on_action(cx.listener(Self::on_move_up_or_previous_snippet))
            .on_action(cx.listener(Self::on_move_down_or_next_snippet))
            .on_action(cx.listener(|this, _: &MoveToPreviousSnippet, window, cx| {
                this.focus_adjacent_snippet(-1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveToNextSnippet, window, cx| {
                this.focus_adjacent_snippet(1, window, cx)
            }))
            .on_action(cx.listener(Self::on_increase_font_size))
            .on_action(cx.listener(Self::on_decrease_font_size))
            .on_mouse_move(cx.listener(Self::update_title_bar_drag))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::finish_tab_drag))
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(if cfg!(target_os = "macos") {
                div()
                    .h(px(34.))
                    .pl(px(80.))
                    .flex_none()
                    .bg(cx.theme().title_bar)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(self.render_tab_bar(cx))
                    .into_any_element()
            } else {
                TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(self.render_tab_bar(cx))
                    .into_any_element()
            })
            .child(self.render_snippets(cx))
            .child(self.render_status_bar(cx))
            .children(Root::render_dialog_layer(window, cx))
            .children(Root::render_sheet_layer(window, cx))
            .children(Root::render_notification_layer(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        caret_reveal_delta, concise_format_error, language_selection_from_label,
        language_selection_index, next_roll_number, remap_cursor, snippet_reveal_delta,
    };
    use crate::detection::{DetectedLanguage, LanguageSelection};

    #[test]
    fn caret_reveal_scrolls_only_as_far_as_needed_to_show_the_visual_row() {
        use gpui::px;

        let delta = |start, end| caret_reveal_delta(px(100.)..px(300.), &(px(start)..px(end)));
        assert_eq!(delta(100., 120.), px(0.));
        assert_eq!(delta(280., 300.), px(0.));
        assert_eq!(delta(95., 115.), px(5.));
        assert_eq!(delta(285., 305.), px(-5.));
        assert_eq!(delta(-500., -480.), px(600.));
        assert_eq!(delta(700., 720.), px(-420.));
        assert_eq!(delta(300., 600.), px(-200.));
    }

    #[test]
    fn activation_preserves_partial_visibility_and_reveals_nearest_rows() {
        use gpui::px;
        let delta = |block: std::ops::Range<f32>, text: std::ops::Range<f32>| {
            snippet_reveal_delta(
                px(100.)..px(300.),
                px(block.start)..px(block.end),
                px(text.start)..px(text.end),
                px(20.),
            )
        };
        // Even a sliver of the target block is enough to leave the roll alone.
        assert_eq!(delta(299.0..1000.0, 315.0..995.0), px(0.));
        assert_eq!(delta(-600.0..101.0, -580.0..100.0), px(0.));
        // Account for the header above the first row and padding below the last.
        assert_eq!(delta(300.0..1000.0, 315.0..995.0), px(-75.));
        assert_eq!(delta(-600.0..100.0, -585.0..95.0), px(65.));
        // A one-row snippet only needs one row of space.
        assert_eq!(delta(400.0..440.0, 415.0..435.0), px(-135.));
    }

    #[test]
    fn new_roll_number_follows_the_latest_remaining_default_name() {
        assert_eq!(next_roll_number(["Roll 1"]), 2);
        assert_eq!(next_roll_number(["Roll 1", "Roll 2", "Roll 3"]), 4);
        assert_eq!(next_roll_number(["Roll 1", "Roll 3", "Roll 2"]), 4);
    }

    #[test]
    fn language_picker_values_map_to_stable_selections() {
        assert_eq!(
            language_selection_from_label("Auto · Bash"),
            Some(LanguageSelection::Auto)
        );
        assert_eq!(
            language_selection_from_label("TypeScript"),
            Some(LanguageSelection::Explicit(DetectedLanguage::TypeScript))
        );
        assert_eq!(language_selection_from_label("Unknown"), None);
        assert_eq!(language_selection_index(LanguageSelection::Auto), 0);
        assert_eq!(
            language_selection_index(LanguageSelection::Explicit(DetectedLanguage::Text)),
            1
        );
    }

    #[test]
    fn formatting_cursor_keeps_stable_edges_and_suffixes() {
        assert_eq!(remap_cursor("abc", "a b c\n", 0), 0);
        assert_eq!(remap_cursor("abc", "a b c\n", 3), 6);
        assert_eq!(
            remap_cursor("let  name = value", "let name = value\n", 12),
            11
        );
        assert_eq!(remap_cursor("λ=1", "λ = 1\n", 2), 2);
    }

    #[test]
    fn formatting_errors_stay_compact_for_notifications() {
        assert_eq!(
            concise_format_error("\nUnexpected token\nline 2 details"),
            "Unexpected token"
        );
        assert_eq!(concise_format_error("\n\n"), "invalid syntax");
    }
}
