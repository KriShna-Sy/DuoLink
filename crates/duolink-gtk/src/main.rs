//! duolink-gtk: the Duolink window. A thin client of `duolinkd` over its
//! control socket; it holds no state of its own, so closing it costs nothing.

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

const APP_ID: &str = "io.github.krishnasy.Duolink";

fn control_path() -> PathBuf {
    std::env::var_os("DUOLINK_CONTROL")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join("duolink.sock")
        })
}

/// One request to the service. Local and quick, so it runs on the UI thread
/// with a short timeout rather than pulling in an async runtime.
fn call(req: Value) -> Result<Value, String> {
    let s = UnixStream::connect(control_path()).map_err(|_| "service not running".to_string())?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    let mut line = serde_json::to_vec(&req).map_err(|e| e.to_string())?;
    line.push(b'\n');
    (&s).write_all(&line).map_err(|e| e.to_string())?;
    let mut reply = String::new();
    BufReader::new(&s)
        .read_line(&mut reply)
        .map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&reply).map_err(|e| e.to_string())?;
    if v["ok"] == true {
        Ok(v["result"].clone())
    } else {
        Err(v["error"].as_str().unwrap_or("error").to_owned())
    }
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

struct Ui {
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    devices: gtk::ListBox,
    content: gtk::Box,
    content_page: adw::NavigationPage,
    split: adw::NavigationSplitView,
    selected: RefCell<Option<String>>,
    ids: RefCell<Vec<String>>,
    /// Last state drawn, so the periodic refresh only redraws on change.
    last: RefCell<String>,
    /// The SMS thread open in the Messages view, if any.
    thread: RefCell<Option<i64>>,
    /// Text typed in the message box, kept across redraws.
    draft: RefCell<String>,
}

impl Ui {
    fn toast(&self, msg: &str) {
        self.toasts.add_toast(adw::Toast::new(msg));
    }

    /// Runs a command and reports failures as a toast.
    fn act(self: &Rc<Self>, req: Value, ok: Option<&str>) {
        match call(req) {
            Ok(_) => {
                if let Some(m) = ok {
                    self.toast(m);
                }
            }
            Err(e) => self.toast(&e),
        }
        self.refresh(true);
    }

    fn refresh(self: &Rc<Self>, force: bool) {
        let state = call(json!({"cmd": "devices"}));
        let mut data = json!({});
        if let (Ok(st), Some(id)) = (&state, self.selected.borrow().clone()) {
            let paired = st["devices"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|d| d["id"] == id.as_str() && d["paired"] == true);
            if paired {
                data["notes"] =
                    call(json!({"cmd": "notifications", "id": id})).unwrap_or(Value::Null);
                data["convs"] =
                    call(json!({"cmd": "conversations", "id": id})).unwrap_or(Value::Null);
                if let Some(t) = *self.thread.borrow() {
                    data["thread"] = call(json!({"cmd": "conversation", "id": id, "thread": t}))
                        .unwrap_or(Value::Null);
                }
            }
        }
        let key = format!(
            "{state:?}{data}{:?}{:?}",
            self.selected.borrow(),
            self.thread.borrow()
        );
        if !force && *self.last.borrow() == key {
            return;
        }
        *self.last.borrow_mut() = key;
        match state {
            Ok(st) => self.draw(&st, &data),
            Err(e) => self.draw_offline(&e),
        }
    }

    fn clear(&self, b: &impl IsA<gtk::Widget>) {
        let b = b.as_ref();
        while let Some(c) = b.first_child() {
            c.unparent();
        }
    }

    fn draw_offline(self: &Rc<Self>, err: &str) {
        self.devices.remove_all();
        self.ids.borrow_mut().clear();
        self.clear(&self.content);
        let page = adw::StatusPage::builder()
            .icon_name("network-offline-symbolic")
            .title("Duolink is not running")
            .description(format!(
                "Start it with “systemctl --user start duolinkd”. ({err})"
            ))
            .vexpand(true)
            .build();
        self.content.append(&page);
        self.content_page.set_title("Duolink");
    }

    fn draw(self: &Rc<Self>, st: &Value, data: &Value) {
        let devices: Vec<Value> = st["devices"].as_array().cloned().unwrap_or_default();
        // Keep the selection valid; pick the first device by default.
        {
            let mut sel = self.selected.borrow_mut();
            if sel
                .as_ref()
                .is_none_or(|id| !devices.iter().any(|d| d["id"] == id.as_str()))
            {
                *sel = devices.first().map(|d| s(&d["id"]));
            }
        }
        let selected = self.selected.borrow().clone();

        self.devices.remove_all();
        let mut ids = Vec::new();
        for d in &devices {
            let row = adw::ActionRow::builder()
                .title(s(&d["name"]))
                .subtitle(status_line(d))
                .use_markup(false)
                .activatable(true)
                .build();
            let icon = if d["type"] == "phone" {
                "phone-symbolic"
            } else {
                "computer-symbolic"
            };
            row.add_prefix(&gtk::Image::from_icon_name(icon));
            self.devices.append(&row);
            if selected.as_deref() == Some(d["id"].as_str().unwrap_or_default()) {
                self.devices.select_row(Some(&row));
            }
            ids.push(s(&d["id"]));
        }
        *self.ids.borrow_mut() = ids;

        self.clear(&self.content);
        let Some(d) = devices.iter().find(|d| Some(s(&d["id"])) == selected) else {
            let me = &st["self"];
            let page = adw::StatusPage::builder()
                .icon_name("phone-symbolic")
                .title("No phone yet")
                .description(format!(
                    "Open Duolink or KDE Connect on your phone, on the same Wi-Fi as this computer. It sees this computer as “{}”.",
                    s(&me["name"])
                ))
                .vexpand(true)
                .build();
            let qr = button("Pair with QR code", Some("suggested-action"));
            qr.add_css_class("pill");
            qr.set_halign(gtk::Align::Center);
            let ui = self.clone();
            qr.connect_clicked(move |_| ui.qr_dialog());
            page.set_child(Some(&qr));
            self.content.append(&page);
            self.content_page.set_title("Duolink");
            return;
        };
        self.content_page.set_title(&s(&d["name"]));
        self.draw_device(d, data);
    }

    fn draw_device(self: &Rc<Self>, d: &Value, data: &Value) {
        let id = s(&d["id"]);
        let paired = d["paired"] == true;
        let connected = d["connected"] == true;
        let notes = &data["notes"];
        if paired && self.thread.borrow().is_some() {
            return self.draw_thread(&id, connected, &data["thread"]);
        }
        let body = gtk::Box::new(gtk::Orientation::Vertical, 18);
        body.set_margin_top(18);
        body.set_margin_bottom(18);
        body.set_margin_start(18);
        body.set_margin_end(18);

        // Pairing comes first when it is in progress.
        match d["pairing"].as_str() {
            Some("incoming") => {
                let g = adw::StatusPage::builder()
                    .icon_name("dialog-password-symbolic")
                    .title(s(&d["code"]))
                    .description(format!(
                        "{} wants to pair. Accept only if the phone shows this same code.",
                        s(&d["name"])
                    ))
                    .build();
                let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                buttons.set_halign(gtk::Align::Center);
                let accept = button("Accept", Some("suggested-action"));
                let reject = button("Reject", None);
                for b in [&accept, &reject] {
                    b.add_css_class("pill");
                    buttons.append(b);
                }
                let (ui, i) = (self.clone(), id.clone());
                accept.connect_clicked(move |_| {
                    ui.act(json!({"cmd": "accept", "id": i}), Some("Paired"))
                });
                let (ui, i) = (self.clone(), id.clone());
                reject.connect_clicked(move |_| ui.act(json!({"cmd": "reject", "id": i}), None));
                g.set_child(Some(&buttons));
                body.append(&g);
            }
            Some("requested") => {
                let st = adw::StatusPage::builder()
                    .icon_name("dialog-password-symbolic")
                    .title(s(&d["code"]))
                    .description("Check that the phone shows this code, then accept there.")
                    .build();
                body.append(&st);
            }
            _ if !paired && connected => {
                let st = adw::StatusPage::builder()
                    .icon_name("phone-symbolic")
                    .title("Not paired")
                    .description("Pair to share notifications, files and the clipboard. Both screens will show the same code.")
                    .build();
                let pair = button("Pair", Some("suggested-action"));
                pair.set_halign(gtk::Align::Center);
                pair.add_css_class("pill");
                let (ui, i) = (self.clone(), id.clone());
                pair.connect_clicked(move |_| ui.act(json!({"cmd": "pair", "id": i}), None));
                st.set_child(Some(&pair));
                body.append(&st);
            }
            _ => {}
        }

        if paired {
            let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let send_file = button("Send file…", Some("suggested-action"));
            let send_clip = button("Send clipboard", None);
            let ping = button("Ping", None);
            for b in [&send_file, &send_clip, &ping] {
                b.set_sensitive(connected);
                actions.append(b);
            }
            if d["transport"] == "bluetooth" {
                send_file.set_sensitive(false);
                send_file
                    .set_tooltip_text(Some("Files need Wi-Fi; Bluetooth carries messages only"));
            }
            let (ui, i) = (self.clone(), id.clone());
            send_file.connect_clicked(move |_| ui.pick_and_send(&i));
            let (ui, i) = (self.clone(), id.clone());
            send_clip.connect_clicked(move |_| ui.send_clipboard(&i));
            let (ui, i) = (self.clone(), id.clone());
            ping.connect_clicked(move |_| {
                ui.act(json!({"cmd": "ping", "id": i}), Some("Ping sent"))
            });
            body.append(&actions);

            if let Some(c) = d["call"].as_object() {
                body.append(&self.call_group(&id, c));
            }
            body.append(&self.messages_group(&id, connected, &data["convs"]));

            let g = adw::PreferencesGroup::builder()
                .title("Notifications")
                .build();
            let list = notes.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                let row = adw::ActionRow::builder()
                    .title(if connected {
                        "No notifications"
                    } else {
                        "Phone is offline"
                    })
                    .build();
                row.add_css_class("dim-label");
                g.add(&row);
            }
            for n in list.iter().rev() {
                g.add(&self.notification_row(&id, n));
            }
            body.append(&g);

            let received: Vec<Value> = d["received"].as_array().cloned().unwrap_or_default();
            if !received.is_empty() {
                let g = adw::PreferencesGroup::builder().title("Received").build();
                for item in received.iter().rev().take(20) {
                    g.add(&self.received_row(&s(item)));
                }
                body.append(&g);
            }

            let unpair = button("Unpair", Some("destructive-action"));
            unpair.set_halign(gtk::Align::Start);
            let (ui, i) = (self.clone(), id.clone());
            unpair.connect_clicked(move |_| {
                ui.act(json!({"cmd": "unpair", "id": i}), Some("Unpaired"))
            });
            body.append(&unpair);
        } else if !connected {
            let st = adw::StatusPage::builder()
                .icon_name("network-offline-symbolic")
                .title("Offline")
                .build();
            body.append(&st);
        }

        let clamp = adw::Clamp::builder().maximum_size(720).child(&body).build();
        let scroll = gtk::ScrolledWindow::builder()
            .child(&clamp)
            .vexpand(true)
            .build();
        self.content.append(&scroll);
    }

    fn call_group(
        self: &Rc<Self>,
        id: &str,
        c: &serde_json::Map<String, Value>,
    ) -> adw::PreferencesGroup {
        let who = [s(&c["name"]), s(&c["number"])]
            .into_iter()
            .find(|w| !w.is_empty())
            .unwrap_or_else(|| "Unknown number".into());
        let g = adw::PreferencesGroup::new();
        let ringing = c["event"] == "ringing";
        let row = adw::ActionRow::builder()
            .title(if ringing {
                format!("Incoming call from {who}")
            } else {
                format!("On a call with {who}")
            })
            .use_markup(false)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("call-start-symbolic"));
        if ringing {
            let mute = button("Mute ringer", None);
            mute.set_valign(gtk::Align::Center);
            let (ui, i) = (self.clone(), id.to_owned());
            mute.connect_clicked(move |_| {
                ui.act(json!({"cmd": "mute", "id": i}), Some("Ringer muted"))
            });
            row.add_suffix(&mute);
        }
        g.add(&row);
        g
    }

    fn messages_group(
        self: &Rc<Self>,
        id: &str,
        connected: bool,
        convs: &Value,
    ) -> adw::PreferencesGroup {
        let g = adw::PreferencesGroup::builder().title("Messages").build();
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let new = icon_button("document-edit-symbolic", "New message");
        let reload = icon_button("view-refresh-symbolic", "Load messages from the phone");
        for b in [&new, &reload] {
            b.set_sensitive(connected);
            header.append(b);
        }
        let (ui, i) = (self.clone(), id.to_owned());
        new.connect_clicked(move |_| ui.new_message_dialog(&i));
        let (ui, i) = (self.clone(), id.to_owned());
        reload.connect_clicked(move |_| {
            ui.act(
                json!({"cmd": "conversations", "id": i, "refresh": true}),
                None,
            )
        });
        g.set_header_suffix(Some(&header));
        let list = convs.as_array().cloned().unwrap_or_default();
        if list.is_empty() {
            let row = adw::ActionRow::builder()
                .title(if connected {
                    "No messages yet"
                } else {
                    "Phone is offline"
                })
                .subtitle(if connected {
                    "Allow calls and messages in the Duolink app on the phone"
                } else {
                    ""
                })
                .build();
            row.add_css_class("dim-label");
            g.add(&row);
        }
        for c in list.iter().take(30) {
            let last = &c["last"];
            let mut preview: String = s(&last["body"]).chars().take(120).collect();
            if last["type"] == 2 {
                preview = format!("You: {preview}");
            }
            let row = adw::ActionRow::builder()
                .title(people(&c["addresses"]))
                .subtitle(format!("{} · {preview}", when(&last["date"])))
                .subtitle_lines(2)
                .use_markup(false)
                .activatable(true)
                .build();
            let unread = c["unread"].as_u64().unwrap_or(0);
            if unread > 0 {
                let badge = gtk::Label::new(Some(&unread.to_string()));
                badge.add_css_class("accent");
                badge.add_css_class("heading");
                row.add_suffix(&badge);
            }
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            let thread = c["thread"].as_i64();
            let (ui, i) = (self.clone(), id.to_owned());
            row.connect_activated(move |_| {
                if let Some(t) = thread {
                    ui.open_thread(&i, t);
                }
            });
            g.add(&row);
        }
        g
    }

    fn open_thread(self: &Rc<Self>, id: &str, thread: i64) {
        *self.thread.borrow_mut() = Some(thread);
        self.draft.borrow_mut().clear();
        // Ask the phone for the thread's latest messages; they arrive within a poll or two.
        if let Err(e) =
            call(json!({"cmd": "conversation", "id": id, "thread": thread, "refresh": true}))
        {
            self.toast(&e);
        }
        self.refresh(true);
    }

    fn draw_thread(self: &Rc<Self>, id: &str, connected: bool, conv: &Value) {
        let title = people(&conv["addresses"]);
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        bar.set_margin_start(12);
        bar.set_margin_end(12);
        bar.set_margin_top(6);
        let back = icon_button("go-previous-symbolic", "All messages");
        let ui = self.clone();
        back.connect_clicked(move |_| {
            *ui.thread.borrow_mut() = None;
            ui.refresh(true);
        });
        let label = gtk::Label::builder()
            .label(&title)
            .use_markup(false)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .hexpand(true)
            .xalign(0.0)
            .build();
        label.add_css_class("heading");
        bar.append(&back);
        bar.append(&label);
        self.content.append(&bar);

        let msgs = gtk::Box::new(gtk::Orientation::Vertical, 8);
        msgs.set_margin_top(12);
        msgs.set_margin_bottom(12);
        msgs.set_margin_start(12);
        msgs.set_margin_end(12);
        let list = conv["messages"].as_array().cloned().unwrap_or_default();
        if list.is_empty() {
            let st = adw::StatusPage::builder()
                .icon_name("mail-unread-symbolic")
                .title("Loading messages…")
                .build();
            msgs.append(&st);
        }
        for m in &list {
            let mine = m["type"] != 1;
            let bubble = gtk::Box::new(gtk::Orientation::Vertical, 2);
            bubble.add_css_class("card");
            bubble.set_halign(if mine {
                gtk::Align::End
            } else {
                gtk::Align::Start
            });
            let text = gtk::Label::builder()
                .label(s(&m["body"]))
                .use_markup(false)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .selectable(true)
                .max_width_chars(48)
                .xalign(0.0)
                .margin_top(8)
                .margin_start(12)
                .margin_end(12)
                .build();
            let mut meta = when(&m["date"]);
            match m["type"].as_i64() {
                Some(4) | Some(6) => meta.push_str(" · sending"),
                Some(5) => meta.push_str(" · failed"),
                _ => {}
            }
            let time = gtk::Label::builder()
                .label(meta)
                .xalign(if mine { 1.0 } else { 0.0 })
                .margin_bottom(6)
                .margin_start(12)
                .margin_end(12)
                .build();
            time.add_css_class("caption");
            time.add_css_class("dim-label");
            bubble.append(&text);
            bubble.append(&time);
            msgs.append(&bubble);
        }
        let clamp = adw::Clamp::builder().maximum_size(720).child(&msgs).build();
        let scroll = gtk::ScrolledWindow::builder()
            .child(&clamp)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        self.content.append(&scroll);
        // Show the newest message once the list has its size.
        let adj = scroll.vadjustment();
        adj.connect_changed(|a| a.set_value(a.upper()));

        let composer = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        composer.set_margin_start(12);
        composer.set_margin_end(12);
        composer.set_margin_bottom(12);
        let entry = gtk::Entry::builder()
            .placeholder_text(if connected {
                "Text message"
            } else {
                "Phone is offline"
            })
            .text(self.draft.borrow().as_str())
            .hexpand(true)
            .sensitive(connected)
            .build();
        let send = icon_button("mail-send-symbolic", "Send");
        send.remove_css_class("flat");
        send.add_css_class("suggested-action");
        send.set_sensitive(connected);
        composer.append(&entry);
        composer.append(&send);
        self.content.append(&composer);
        let ui = self.clone();
        entry.connect_changed(move |e| *ui.draft.borrow_mut() = e.text().to_string());
        let thread = conv["thread"].as_i64();
        let go = {
            let (ui, i, entry) = (self.clone(), id.to_owned(), entry.clone());
            move || {
                let text = entry.text().to_string();
                if text.trim().is_empty() {
                    return;
                }
                match call(json!({"cmd": "sms", "id": i, "thread": thread, "message": text})) {
                    Ok(_) => {
                        ui.draft.borrow_mut().clear();
                        entry.set_text("");
                        ui.toast("Sending from the phone");
                    }
                    Err(e) => ui.toast(&e),
                }
            }
        };
        let go2 = go.clone();
        entry.connect_activate(move |_| go2());
        send.connect_clicked(move |_| go());
        if connected {
            entry.grab_focus();
            entry.set_position(-1);
        }
    }

    fn new_message_dialog(self: &Rc<Self>, id: &str) {
        let dialog = adw::MessageDialog::new(Some(&self.window), Some("New message"), None);
        let fields = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let to = gtk::Entry::builder()
            .placeholder_text("Phone number")
            .input_purpose(gtk::InputPurpose::Phone)
            .build();
        let text = gtk::Entry::builder()
            .placeholder_text("Message")
            .activates_default(true)
            .build();
        fields.append(&to);
        fields.append(&text);
        dialog.set_extra_child(Some(&fields));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("send", "Send");
        dialog.set_response_appearance("send", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("send"));
        let (ui, i) = (self.clone(), id.to_owned());
        dialog.connect_response(None, move |_, resp| {
            let (number, message) = (to.text().to_string(), text.text().to_string());
            if resp == "send" && !message.trim().is_empty() {
                ui.act(
                    json!({"cmd": "sms", "id": i, "to": [number], "message": message}),
                    Some("Sending from the phone"),
                );
            }
        });
        dialog.present();
    }

    /// Shows a QR code that the Duolink phone app scans to pair at once.
    fn qr_dialog(self: &Rc<Self>) {
        let uri = match call(json!({"cmd": "qr"})) {
            Ok(v) => s(&v["uri"]),
            Err(e) => return self.toast(&e),
        };
        let Some(texture) = qr_texture(&uri) else {
            return self.toast("Could not make a QR code");
        };
        let paired_before = paired_ids();
        let picture = gtk::Picture::for_paintable(&texture);
        picture.set_can_shrink(false);
        picture.set_halign(gtk::Align::Center);
        let page = adw::StatusPage::builder()
            .title("Scan with your phone")
            .description("In the Duolink app on your phone, tap “Scan QR code” and point it here. The code works once, for 5 minutes.")
            .child(&picture)
            .build();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&page));
        let win = adw::Window::builder()
            .title("Pair a phone")
            .modal(true)
            .transient_for(&self.window)
            .default_width(420)
            .default_height(620)
            .content(&view)
            .build();
        win.present();
        // Close by itself once a new phone has paired.
        let (ui, w) = (self.clone(), win.downgrade());
        glib::timeout_add_seconds_local(1, move || {
            let Some(win) = w.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let now = paired_ids();
            if let Some(new) = now.iter().find(|id| !paired_before.contains(id)) {
                *ui.selected.borrow_mut() = Some(new.clone());
                win.close();
                ui.toast("Paired");
                ui.refresh(true);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    fn notification_row(self: &Rc<Self>, id: &str, n: &Value) -> adw::ActionRow {
        let title = if s(&n["title"]).is_empty() {
            s(&n["appName"])
        } else {
            s(&n["title"])
        };
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(format!("{} · {}", s(&n["appName"]), s(&n["text"])))
            .subtitle_lines(3)
            .use_markup(false)
            .build();
        let nid = s(&n["id"]);
        if n["requestReplyId"].is_string() {
            let reply = icon_button("mail-reply-sender-symbolic", "Reply");
            let (ui, i, k, who) = (
                self.clone(),
                id.to_owned(),
                nid.clone(),
                row.title().to_string(),
            );
            reply.connect_clicked(move |_| ui.reply_dialog(&i, &k, &who));
            row.add_suffix(&reply);
        }
        if n["isClearable"] == true {
            let dismiss = icon_button("window-close-symbolic", "Dismiss on phone");
            let (ui, i) = (self.clone(), id.to_owned());
            dismiss.connect_clicked(move |_| {
                ui.act(
                    json!({"cmd": "dismiss", "id": i, "notification": nid}),
                    None,
                )
            });
            row.add_suffix(&dismiss);
        }
        row
    }

    fn received_row(self: &Rc<Self>, item: &str) -> adw::ActionRow {
        let is_file = item.starts_with('/');
        let is_link = item.starts_with("http://") || item.starts_with("https://");
        let title = if is_file {
            Path::new(item)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            item.chars().take(120).collect()
        };
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(if is_file {
                "File in Downloads"
            } else if is_link {
                "Link"
            } else {
                "Text"
            })
            .use_markup(false)
            .activatable(is_file || is_link)
            .build();
        let item = item.to_owned();
        let win = self.window.clone();
        row.connect_activated(move |_| {
            if is_file {
                gtk::FileLauncher::new(Some(&gio::File::for_path(&item))).launch(
                    Some(&win),
                    gio::Cancellable::NONE,
                    |_| {},
                );
            } else if is_link {
                gtk::UriLauncher::new(&item).launch(Some(&win), gio::Cancellable::NONE, |_| {});
            }
        });
        row
    }

    fn reply_dialog(self: &Rc<Self>, id: &str, notif: &str, who: &str) {
        let dialog =
            adw::MessageDialog::new(Some(&self.window), Some(&format!("Reply to {who}")), None);
        let entry = gtk::Entry::builder()
            .placeholder_text("Message")
            .activates_default(true)
            .build();
        dialog.set_extra_child(Some(&entry));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("send", "Send");
        dialog.set_response_appearance("send", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("send"));
        let (ui, i, k) = (self.clone(), id.to_owned(), notif.to_owned());
        dialog.connect_response(None, move |_, resp| {
            let text = entry.text().to_string();
            if resp == "send" && !text.trim().is_empty() {
                ui.act(
                    json!({"cmd": "reply", "id": i, "notification": k, "message": text}),
                    Some("Reply sent"),
                );
            }
        });
        dialog.present();
    }

    fn pick_and_send(self: &Rc<Self>, id: &str) {
        let dialog = gtk::FileDialog::builder()
            .title("Send a file to the phone")
            .modal(true)
            .build();
        let (ui, i) = (self.clone(), id.to_owned());
        dialog.open(Some(&self.window), gio::Cancellable::NONE, move |res| {
            if let Ok(file) = res
                && let Some(path) = file.path()
            {
                ui.act(
                    json!({"cmd": "share", "id": i, "path": path}),
                    Some("Sending file"),
                );
            }
        });
    }

    /// The window has focus, so it may read the clipboard even on GNOME Wayland.
    fn send_clipboard(self: &Rc<Self>, id: &str) {
        let (ui, i) = (self.clone(), id.to_owned());
        self.window
            .clipboard()
            .read_text_async(gio::Cancellable::NONE, move |res| match res {
                Ok(Some(text)) if !text.is_empty() => ui.act(
                    json!({"cmd": "clipboard", "id": i, "text": text.as_str()}),
                    Some("Clipboard sent"),
                ),
                _ => ui.toast("The clipboard has no text"),
            });
    }
}

fn status_line(d: &Value) -> String {
    let mut parts = vec![match (d["paired"] == true, d["connected"] == true) {
        (true, true) if d["transport"] == "bluetooth" => "Connected over Bluetooth".to_owned(),
        (true, true) => "Connected".to_owned(),
        (true, false) => "Offline".to_owned(),
        (false, _) => "Not paired".to_owned(),
    }];
    if let Some(b) = d["battery"].as_object() {
        let charging = if b["charging"] == true {
            ", charging"
        } else {
            ""
        };
        parts.push(format!("{}%{charging}", b["charge"]));
    }
    if d["pairing"] == "incoming" {
        parts.push("wants to pair".into());
    }
    parts.join(" · ")
}

fn paired_ids() -> Vec<String> {
    call(json!({"cmd": "devices"}))
        .ok()
        .and_then(|v| v["devices"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|d| d["paired"] == true)
        .map(|d| s(&d["id"]))
        .collect()
}

/// Renders `text` as a black-on-white QR code texture with a quiet zone.
fn qr_texture(text: &str) -> Option<gtk::gdk::MemoryTexture> {
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    let n = code.width();
    let colors = code.to_colors();
    let (scale, quiet) = (4usize, 4usize);
    let size = (n + 2 * quiet) * scale;
    let mut px = vec![255u8; size * size * 3];
    for y in 0..n {
        for x in 0..n {
            if colors[y * n + x] == qrcode::Color::Dark {
                for dy in 0..scale {
                    let row = ((y + quiet) * scale + dy) * size;
                    for dx in 0..scale {
                        let i = (row + (x + quiet) * scale + dx) * 3;
                        px[i..i + 3].fill(0);
                    }
                }
            }
        }
    }
    Some(gtk::gdk::MemoryTexture::new(
        size as i32,
        size as i32,
        gtk::gdk::MemoryFormat::R8g8b8,
        &glib::Bytes::from_owned(px),
        size * 3,
    ))
}

/// Names (or numbers) of the people in a conversation.
fn people(addresses: &Value) -> String {
    let names: Vec<String> = addresses
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            let name = s(&a["name"]);
            if name.is_empty() {
                s(&a["address"])
            } else {
                name
            }
        })
        .collect();
    if names.is_empty() {
        "Unknown".into()
    } else {
        names.join(", ")
    }
}

/// A message time: the clock time today, otherwise the date.
fn when(ms: &Value) -> String {
    let Some(ms) = ms.as_i64() else {
        return String::new();
    };
    let Ok(t) = glib::DateTime::from_unix_local(ms / 1000) else {
        return String::new();
    };
    let today = glib::DateTime::now_local()
        .map(|n| n.ymd() == t.ymd())
        .unwrap_or(false);
    let fmt = if today { "%H:%M" } else { "%e %b, %H:%M" };
    t.format(fmt)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn button(label: &str, class: Option<&str>) -> gtk::Button {
    let b = gtk::Button::with_label(label);
    if let Some(c) = class {
        b.add_css_class(c);
    }
    b
}

fn icon_button(icon: &str, tip: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(icon);
    b.set_tooltip_text(Some(tip));
    b.set_valign(gtk::Align::Center);
    b.add_css_class("flat");
    b
}

fn build(app: &adw::Application) {
    let devices = gtk::ListBox::new();
    devices.add_css_class("navigation-sidebar");
    let sidebar_view = adw::ToolbarView::new();
    let sidebar_header = adw::HeaderBar::new();
    let refresh = gtk::Button::from_icon_name("view-refresh-symbolic");
    refresh.set_tooltip_text(Some("Search the network again"));
    sidebar_header.pack_start(&refresh);
    let qr = gtk::Button::from_icon_name("list-add-symbolic");
    qr.set_tooltip_text(Some("Pair a phone with a QR code"));
    sidebar_header.pack_end(&qr);
    sidebar_view.add_top_bar(&sidebar_header);
    sidebar_view.set_content(Some(
        &gtk::ScrolledWindow::builder()
            .child(&devices)
            .vexpand(true)
            .build(),
    ));
    let sidebar_page = adw::NavigationPage::new(&sidebar_view, "Devices");

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let content_view = adw::ToolbarView::new();
    content_view.add_top_bar(&adw::HeaderBar::new());
    content_view.set_content(Some(&content));
    let content_page = adw::NavigationPage::new(&content_view, "Duolink");

    let split = adw::NavigationSplitView::new();
    split.set_sidebar(Some(&sidebar_page));
    split.set_content(Some(&content_page));
    split.set_min_sidebar_width(240.0);

    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&split));
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Duolink")
        .default_width(920)
        .default_height(640)
        .width_request(360)
        .height_request(300)
        .content(&toasts)
        .build();
    // Collapse to one pane on narrow screens.
    let bp = adw::Breakpoint::new(
        adw::BreakpointCondition::parse("max-width: 600sp").expect("valid condition"),
    );
    bp.add_setter(&split, "collapsed", Some(&true.to_value()));
    window.add_breakpoint(bp);

    let ui = Rc::new(Ui {
        window: window.clone(),
        toasts,
        devices: devices.clone(),
        content,
        content_page,
        split,
        selected: RefCell::new(None),
        ids: RefCell::new(Vec::new()),
        last: RefCell::new(String::new()),
        thread: RefCell::new(None),
        draft: RefCell::new(String::new()),
    });
    let u = ui.clone();
    devices.connect_row_activated(move |_, row| {
        let id = u.ids.borrow().get(row.index() as usize).cloned();
        if id.is_some() && *u.selected.borrow() != id {
            *u.selected.borrow_mut() = id;
            *u.thread.borrow_mut() = None;
            u.refresh(true);
        }
        u.split.set_show_content(true);
    });
    let u = ui.clone();
    refresh.connect_clicked(move |_| u.act(json!({"cmd": "refresh"}), Some("Searching…")));
    let u = ui.clone();
    qr.connect_clicked(move |_| u.qr_dialog());

    ui.refresh(true);
    // Cheap local poll while the window is open; the service itself never polls.
    let weak = Rc::downgrade(&ui);
    glib::timeout_add_seconds_local(2, move || match weak.upgrade() {
        Some(ui) => {
            if ui.window.is_visible() {
                ui.refresh(false);
            }
            glib::ControlFlow::Continue
        }
        None => glib::ControlFlow::Break,
    });
    window.present();
}

fn main() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(build);
    app.run()
}
