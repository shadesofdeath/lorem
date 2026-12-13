//! Preferences › Integrations (§17.2, §16): Last.fm (Scrobble checkbox,
//! Connect · I have authorized · Disconnect, status line), ListenBrainz
//! (Submit checkbox, user token + Validate, status line) and Discord (checkbox,
//! client id). The checkboxes and boxes are kept with OK / Apply; the account
//! buttons act at once. Without a Last.fm API key the Last.fm group is disabled
//! with the note "API key not set".

use super::{style_edit, Buttons, Env};
use crate::geom::{px, Rect};
use crate::sys::d2d::Gfx;
use crate::sys::edit::Edit;
use crate::sys::window::WindowId;
use crate::t;
use crate::ui::draw::{font, Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::widgets::controls::{self, CheckLook, BUTTON_H, CHECK_ROW, EDIT_H};

/// Control ids of the text boxes.
pub const TOKEN_ID: u16 = 270;
pub const CLIENT_ID: u16 = 271;
const EN_CHANGE: u16 = 0x0300;
const EN_SETFOCUS: u16 = 0x0100;

const ROW: i32 = 20;
const GAP: i32 = 6;
/// Space between two groups.
const GROUP_GAP: i32 = 18;
/// Label column of the text boxes.
const LABEL_W: i32 = 76;
/// Widest text box.
const EDIT_W: i32 = 290;

// The page's texts are read when it lays out and paints (§18); the group
// titles are the services' names and stay as they are.

fn validate_label() -> &'static str {
    t!("dialog.integrations.validate")
}

fn token_cue() -> &'static str {
    t!("dialog.integrations.token_cue")
}

fn client_cue() -> &'static str {
    t!("dialog.integrations.client_cue")
}

/// What the Last.fm account button does.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Account {
    Connect,
    Authorized,
    Disconnect,
}

impl Account {
    /// Connect, I have authorized, Disconnect.
    pub fn label(self) -> &'static str {
        match self {
            Account::Connect => t!("dialog.integrations.connect"),
            Account::Authorized => t!("dialog.integrations.authorized"),
            Account::Disconnect => t!("dialog.integrations.disconnect"),
        }
    }
}

/// Last.fm connection as the page shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LastFmStatus {
    #[default]
    NotConnected,
    /// Connect pressed: waiting for the request token.
    Requesting,
    /// The approval page is open: waiting for "I have authorized".
    Authorizing,
    /// "I have authorized" pressed: waiting for the session.
    Checking,
    /// Connected as this user ("" when the name is not known).
    Connected(String),
    /// Last.fm rejected the session while scrobbling.
    Rejected,
    /// A step failed: the message, and whether "I have authorized" may be
    /// pressed again (the token was not allowed yet).
    Failed(String, bool),
}

impl LastFmStatus {
    /// What the account button does and whether it can be pressed.
    pub fn account(&self) -> (Account, bool) {
        match self {
            Self::NotConnected | Self::Rejected | Self::Failed(_, false) => {
                (Account::Connect, true)
            }
            Self::Requesting => (Account::Connect, false),
            Self::Authorizing | Self::Failed(_, true) => (Account::Authorized, true),
            Self::Checking => (Account::Authorized, false),
            Self::Connected(_) => (Account::Disconnect, true),
        }
    }

    /// Label of the account button and whether it can be pressed.
    pub fn button(&self) -> (&'static str, bool) {
        let (account, enabled) = self.account();
        (account.label(), enabled)
    }

    /// The status line.
    pub fn text(&self) -> String {
        match self {
            Self::NotConnected => t!("dialog.integrations.not_connected").into(),
            Self::Requesting => t!("dialog.integrations.requesting").into(),
            Self::Authorizing => t!("dialog.integrations.authorizing").into(),
            Self::Checking => t!("dialog.integrations.checking_authorization").into(),
            Self::Connected(user) if user.is_empty() => t!("dialog.integrations.connected").into(),
            Self::Connected(user) => t!("dialog.integrations.connected_as", user = user),
            Self::Rejected => t!("dialog.integrations.lastfm_rejected").into(),
            Self::Failed(message, _) => message.clone(),
        }
    }
}

/// ListenBrainz token check as the page shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LbStatus {
    #[default]
    Unknown,
    Checking,
    /// Valid for this user ("" when the name is not known).
    Valid(String),
    Invalid,
    /// The check failed (message).
    Failed(String),
    /// ListenBrainz rejected the token while submitting.
    Rejected,
}

impl LbStatus {
    /// The status line ("" for none).
    pub fn text(&self) -> String {
        match self {
            Self::Unknown => String::new(),
            Self::Checking => t!("dialog.integrations.checking").into(),
            Self::Valid(user) if user.is_empty() => t!("dialog.integrations.valid").into(),
            Self::Valid(user) => t!("dialog.integrations.valid_for", user = user),
            Self::Invalid => t!("dialog.integrations.invalid").into(),
            Self::Failed(message) => message.clone(),
            Self::Rejected => t!("dialog.integrations.lb_rejected").into(),
        }
    }
}

/// What the page shows that the application knows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// A Last.fm API key and secret are available (config or built in).
    pub has_key: bool,
    pub lastfm: LastFmStatus,
    pub lb: LbStatus,
    /// The token `lb` is about: shown only while the box holds it.
    pub lb_token: String,
}

/// The settings of the page (`[lastfm] enabled`, `[listenbrainz]`, `[discord]`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Values {
    pub lastfm_enabled: bool,
    pub lb_enabled: bool,
    pub lb_token: String,
    pub discord_enabled: bool,
    pub discord_client_id: String,
}

/// What the page asks the application to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntegrationAction {
    /// OK / Apply: keep these values.
    Save(Values),
    /// Last.fm Connect: get a request token and open the approval page.
    Connect,
    /// Last.fm I have authorized: fetch the session.
    Authorized,
    /// Last.fm Disconnect: forget the session.
    Disconnect,
    /// ListenBrainz Validate this token.
    Validate(String),
}

/// A focusable control of the page.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Item {
    LastFm,
    Account,
    ListenBrainz,
    Token,
    Validate,
    Discord,
    ClientId,
}

#[derive(Clone, Copy, Debug, Default)]
struct PageLayout {
    lastfm_title: Rect,
    lastfm: Rect,
    account_status: Rect,
    lb_title: Rect,
    lb: Rect,
    token_label: Rect,
    token: Rect,
    lb_status: Rect,
    discord_title: Rect,
    discord: Rect,
    client_label: Rect,
    client: Rect,
}

pub struct IntegrationsPage {
    /// As shown.
    values: Values,
    /// As in the settings.
    saved: Values,
    status: Status,
    token: Option<Edit>,
    client: Option<Edit>,
    /// Account button (Connect / I have authorized / Disconnect) and Validate.
    buttons: Buttons,
    hover: Option<Item>,
    l: PageLayout,
}

impl IntegrationsPage {
    /// The page of the Preferences window `win`, with hidden text boxes.
    pub fn new(win: WindowId, env: &Env, scale: f32) -> IntegrationsPage {
        let mut page = IntegrationsPage::detached();
        let make = |id: u16, limit: usize, cue: &str| match Edit::create(
            win,
            id,
            Rect::new(0, 0, 0, 0),
            false,
            12,
        ) {
            Ok(mut e) => {
                style_edit(&mut e, win, env.t, scale, env.t.control_bg);
                e.set_limit(limit);
                e.set_cue(cue);
                e.show(false);
                Some(e)
            }
            Err(e) => {
                crate::log_error!("preferences box: {e}");
                None
            }
        };
        page.token = make(TOKEN_ID, 128, token_cue());
        page.client = make(CLIENT_ID, 32, client_cue());
        page
    }

    /// Without text boxes (snapshot mode draws their text).
    pub fn detached() -> IntegrationsPage {
        IntegrationsPage {
            values: Values::default(),
            saved: Values::default(),
            status: Status::default(),
            token: None,
            client: None,
            buttons: Buttons::new(&[Account::Connect.label(), validate_label()], None),
            hover: None,
            l: PageLayout::default(),
        }
    }

    /// The saved settings and the status (when the window opens).
    pub fn set(&mut self, values: Values, status: Status) {
        if let Some(e) = &self.token {
            e.set_text(&values.lb_token);
        }
        if let Some(e) = &self.client {
            e.set_text(&values.discord_client_id);
        }
        self.saved = values.clone();
        self.values = values;
        self.set_status(status);
    }

    pub fn set_status(&mut self, status: Status) {
        self.status = status;
        self.update_buttons();
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// The ListenBrainz status for the token in the box.
    fn lb_status(&self) -> LbStatus {
        if self.status.lb_token == self.values.lb_token.trim() {
            self.status.lb.clone()
        } else {
            LbStatus::Unknown
        }
    }

    fn update_buttons(&mut self) {
        let (label, enabled) = self.status.lastfm.button();
        self.buttons.labels = vec![label, validate_label()];
        self.buttons.disabled = vec![
            !(enabled && self.status.has_key),
            self.values.lb_token.trim().is_empty() || self.lb_status() == LbStatus::Checking,
        ];
    }

    /// Shows or hides the text boxes with the page.
    pub fn show(&self, visible: bool) {
        for e in [&self.token, &self.client].into_iter().flatten() {
            e.show(visible);
        }
    }

    pub fn retheme(&mut self, win: WindowId, env: &Env, scale: f32) {
        for e in [self.token.as_mut(), self.client.as_mut()]
            .into_iter()
            .flatten()
        {
            style_edit(e, win, env.t, scale, env.t.control_bg);
        }
        self.relabel();
    }

    /// The interface language changed (§18): the boxes' cue banners (native
    /// texts set at creation) and the button labels. Also done by
    /// [`Self::retheme`]; the window lays the page out again afterwards, since
    /// the label column and the buttons follow their texts.
    pub fn relabel(&mut self) {
        if let Some(e) = &self.token {
            e.set_cue(token_cue());
        }
        if let Some(e) = &self.client {
            e.set_cue(client_cue());
        }
        self.update_buttons();
    }

    /// Lays the page out in `area` (the right side of the window).
    pub fn layout(&mut self, gfx: &Gfx, area: Rect, s: f32) {
        let (x, w) = (area.x, area.w);
        let gap = px(GAP, s);
        let row = px(ROW, s);
        let bh = px(BUTTON_H, s);
        let eh = px(EDIT_H, s);
        let check = px(CHECK_ROW, s);
        let group_gap = px(GROUP_GAP, s);
        // The label column grows when a label (a longer translation) does not fit.
        let label = [
            t!("dialog.integrations.user_token"),
            t!("dialog.integrations.client_id"),
        ]
        .iter()
        .map(|l| gfx.measure(l, font(s, W_REGULAR)))
        .fold(0.0f32, f32::max);
        let lw = if label <= (px(LABEL_W, s) - gap) as f32 {
            px(LABEL_W, s)
        } else {
            label.ceil() as i32 + gap
        };
        let bw = [Account::Connect, Account::Authorized, Account::Disconnect]
            .iter()
            .map(|a| controls::button_width(gfx, a.label(), s))
            .max()
            .unwrap_or(0);
        let vw = controls::button_width(gfx, validate_label(), s);
        let ew = px(EDIT_W, s).min((w - lw - gap - vw).max(0));

        let mut y = area.y;
        let mut next = |h: i32, after: i32| {
            let r = (y, h);
            y += h + after;
            r
        };
        let (ty, th) = next(row, gap);
        let lastfm_title = Rect::new(x, ty, w, th);
        let (cy, ch) = next(check, gap);
        let lastfm = Rect::new(x, cy, w, ch);
        let (by, _) = next(bh, group_gap);
        let account = Rect::new(x, by, bw, bh);
        let account_status =
            Rect::new(account.right() + 2 * gap, by, (w - bw - 2 * gap).max(0), bh);

        let (ty, th) = next(row, gap);
        let lb_title = Rect::new(x, ty, w, th);
        let (cy, ch) = next(check, gap);
        let lb = Rect::new(x, cy, w, ch);
        let (ry, _) = next(bh, 0);
        let token = Rect::new(x + lw, ry + (bh - eh) / 2, ew, eh);
        let token_label = Rect::new(x, ry, lw, bh);
        let validate = Rect::new(token.right() + gap, ry, vw, bh);
        let (sy, sh) = next(row, group_gap);
        let lb_status = Rect::new(token.x, sy, (w - lw).max(0), sh);

        let (ty, th) = next(row, gap);
        let discord_title = Rect::new(x, ty, w, th);
        let (cy, ch) = next(check, gap);
        let discord = Rect::new(x, cy, w, ch);
        let (ry, _) = next(bh, 0);
        let client = Rect::new(x + lw, ry + (bh - eh) / 2, ew, eh);
        let client_label = Rect::new(x, ry, lw, bh);

        self.buttons.rects = vec![account, validate];
        self.l = PageLayout {
            lastfm_title,
            lastfm,
            account_status,
            lb_title,
            lb,
            token_label,
            token,
            lb_status,
            discord_title,
            discord,
            client_label,
            client,
        };
        if let Some(e) = &self.token {
            e.set_rect(controls::edit_child_rect(token, s));
        }
        if let Some(e) = &self.client {
            e.set_rect(controls::edit_child_rect(client, s));
        }
    }

    /// The values differ from the settings (Apply is enabled).
    pub fn is_dirty(&self) -> bool {
        self.values != self.saved
    }

    /// OK / Apply: the values to keep, if they changed.
    pub fn take_save(&mut self) -> Option<IntegrationAction> {
        if !self.is_dirty() {
            return None;
        }
        self.saved = self.values.clone();
        Some(IntegrationAction::Save(self.values.clone()))
    }

    /// Tab order of the enabled controls.
    pub fn focus_order(&self) -> Vec<Item> {
        let disabled = |i: usize| self.buttons.disabled.get(i).copied().unwrap_or(false);
        let mut order = Vec::new();
        if self.status.has_key {
            order.push(Item::LastFm);
        }
        if !disabled(0) {
            order.push(Item::Account);
        }
        order.extend([Item::ListenBrainz, Item::Token]);
        if !disabled(1) {
            order.push(Item::Validate);
        }
        order.extend([Item::Discord, Item::ClientId]);
        order
    }

    /// Gives a text box the keyboard focus; `false` for the other controls
    /// (the window keeps it).
    pub fn focus_item(&self, item: Item) -> bool {
        let edit = match item {
            Item::Token => &self.token,
            Item::ClientId => &self.client,
            _ => return false,
        };
        if let Some(e) = edit {
            e.focus();
        }
        true
    }

    /// The text box whose window is `ctl`.
    pub fn edit_item(&self, ctl: WindowId) -> Option<Item> {
        if self.token.as_ref().is_some_and(|e| e.id() == ctl) {
            Some(Item::Token)
        } else if self.client.as_ref().is_some_and(|e| e.id() == ctl) {
            Some(Item::ClientId)
        } else {
            None
        }
    }

    /// A text box notification: `Some(item)` when it took the focus.
    pub fn command(&mut self, id: u16, code: u16) -> Option<Item> {
        let item = match id {
            TOKEN_ID => Item::Token,
            CLIENT_ID => Item::ClientId,
            _ => return None,
        };
        match code {
            EN_CHANGE => {
                if let (Item::Token, Some(e)) = (item, &self.token) {
                    self.values.lb_token = e.text();
                } else if let (Item::ClientId, Some(e)) = (item, &self.client) {
                    self.values.discord_client_id = e.text();
                }
                self.update_buttons();
                None
            }
            EN_SETFOCUS => Some(item),
            _ => None,
        }
    }

    /// Space / Enter / click on `item`.
    pub fn press(&mut self, item: Item, out: &mut Vec<IntegrationAction>) {
        let enabled = |i: usize| !self.buttons.disabled.get(i).copied().unwrap_or(true);
        match item {
            Item::LastFm if self.status.has_key => {
                self.values.lastfm_enabled = !self.values.lastfm_enabled;
            }
            Item::Account if enabled(0) => out.push(match self.status.lastfm.account().0 {
                Account::Authorized => IntegrationAction::Authorized,
                Account::Disconnect => IntegrationAction::Disconnect,
                Account::Connect => IntegrationAction::Connect,
            }),
            Item::ListenBrainz => self.values.lb_enabled = !self.values.lb_enabled,
            Item::Validate if enabled(1) => {
                out.push(IntegrationAction::Validate(
                    self.values.lb_token.trim().to_string(),
                ));
            }
            Item::Discord => self.values.discord_enabled = !self.values.discord_enabled,
            _ => {}
        }
        self.update_buttons();
    }

    /// The checkbox row or text box under the mouse.
    fn item_at(&self, x: i32, y: i32) -> Option<Item> {
        let l = &self.l;
        [
            (l.lastfm, Item::LastFm),
            (l.lb, Item::ListenBrainz),
            (l.discord, Item::Discord),
            (l.token, Item::Token),
            (l.client, Item::ClientId),
        ]
        .into_iter()
        .find(|(r, _)| r.contains(x, y))
        .map(|(_, item)| item)
    }

    /// Mouse moved: true when something must be repainted.
    pub fn hover_at(&mut self, x: i32, y: i32) -> bool {
        let h = self
            .item_at(x, y)
            .filter(|i| matches!(i, Item::LastFm | Item::ListenBrainz | Item::Discord));
        let changed = std::mem::replace(&mut self.hover, h) != h;
        self.buttons.hover_at(x, y) | changed
    }

    pub fn leave(&mut self) {
        self.hover = None;
        self.buttons.hover = None;
    }

    /// Left button down: the control hit (`true`: a button, which takes the
    /// mouse capture until it is released).
    pub fn mouse_down(
        &mut self,
        x: i32,
        y: i32,
        out: &mut Vec<IntegrationAction>,
    ) -> Option<(Item, bool)> {
        if let Some(i) = self.buttons.at(x, y) {
            self.buttons.pressed = Some(i);
            self.buttons.hover = Some(i);
            return Some((
                if i == 0 {
                    Item::Account
                } else {
                    Item::Validate
                },
                true,
            ));
        }
        let item = self.item_at(x, y)?;
        match item {
            Item::Token | Item::ClientId => {
                self.focus_item(item);
            }
            _ => self.press(item, out),
        }
        Some((item, false))
    }

    /// Left button up: presses the button the press started on.
    pub fn mouse_up(&mut self, x: i32, y: i32, out: &mut Vec<IntegrationAction>) {
        match self.buttons.release(x, y) {
            Some(0) => self.press(Item::Account, out),
            Some(_) => self.press(Item::Validate, out),
            None => {}
        }
    }

    pub fn cancel_press(&mut self) {
        self.buttons.pressed = None;
    }

    /// Draws the page. `focus`: the control with the keyboard focus (cues
    /// shown); `texts`: draw the boxes' text (snapshot mode, no native boxes).
    pub fn paint(&self, cx: &Ctx, focus: Option<Item>, texts: bool) {
        let t = cx.t;
        let l = &self.l;
        let st = &self.status;
        let title = cx.style_w(t.text, W_SEMIBOLD);
        let checkbox = |r: Rect, label: &str, item: Item, checked: bool, disabled: bool| {
            controls::draw_checkbox(
                cx,
                r,
                label,
                CheckLook {
                    checked,
                    hover: self.hover == Some(item),
                    focused: focus == Some(item),
                    disabled,
                },
            );
        };
        // Last.fm.
        cx.c.text("Last.fm", l.lastfm_title, &title);
        checkbox(
            l.lastfm,
            t!("dialog.integrations.lastfm_check"),
            Item::LastFm,
            self.values.lastfm_enabled && st.has_key,
            !st.has_key,
        );
        let (status, color) = if st.has_key {
            let color = match st.lastfm {
                LastFmStatus::Connected(_) => t.text,
                _ => t.text_secondary,
            };
            (st.lastfm.text(), color)
        } else {
            (
                t!("dialog.integrations.no_key").to_string(),
                t.text_secondary,
            )
        };
        cx.text(&status, l.account_status, color);
        // ListenBrainz.
        cx.c.text("ListenBrainz", l.lb_title, &title);
        checkbox(
            l.lb,
            t!("dialog.integrations.lb_check"),
            Item::ListenBrainz,
            self.values.lb_enabled,
            false,
        );
        cx.text(t!("dialog.integrations.user_token"), l.token_label, t.text);
        self.edit_frame(cx, l.token, self.token.as_ref(), focus == Some(Item::Token));
        let lb = self.lb_status();
        let color = match lb {
            LbStatus::Valid(_) => t.text,
            _ => t.text_secondary,
        };
        cx.text(&lb.text(), l.lb_status, color);
        // Discord.
        cx.c.text("Discord", l.discord_title, &title);
        checkbox(
            l.discord,
            t!("dialog.integrations.discord_check"),
            Item::Discord,
            self.values.discord_enabled,
            false,
        );
        cx.text(t!("dialog.integrations.client_id"), l.client_label, t.text);
        self.edit_frame(
            cx,
            l.client,
            self.client.as_ref(),
            focus == Some(Item::ClientId),
        );
        if texts {
            let s = cx.s;
            for (text, cue, r) in [
                (&self.values.lb_token, token_cue(), l.token),
                (&self.values.discord_client_id, client_cue(), l.client),
            ] {
                let er = controls::edit_child_rect(r, s).inset(0, 0, 0, px(3, s));
                if text.is_empty() {
                    cx.text(cue, er, t.text_secondary);
                } else {
                    cx.text(text, er, t.text);
                }
            }
        }
        let bf = match focus {
            Some(Item::Account) => Some(0),
            Some(Item::Validate) => Some(1),
            _ => None,
        };
        self.buttons.draw(cx, bf);
    }

    fn edit_frame(&self, cx: &Ctx, r: Rect, edit: Option<&Edit>, focused: bool) {
        controls::draw_edit_frame(cx, r, focused || edit.is_some_and(Edit::has_focus));
    }
}
