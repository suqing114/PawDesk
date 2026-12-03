//! Control panel (egui). Edits the shared preset document; the engine thread
//! applies the changes live.

use crate::engine::{self, Kind};
use crate::preset;
use eframe::egui;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;

pub const TITLE: &str = "PawDesk";

fn tr<'a>(zh: &'a str, en: &'a str) -> &'a str {
    if crate::config::zh() {
        zh
    } else {
        en
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Scene,
    Input,
    Presets,
    Settings,
    Packer,
    Log,
}

struct PackEntry {
    file: String,
    title: String,
    workshop: bool,
}

struct Packer {
    src: String,
    item_type: usize,
    title_zh: String,
    title_en: String,
    desc: String,
    provider: String,
    out_name: String,
    result: String,
}

pub struct App {
    tab: Tab,
    packs: HashMap<String, Vec<PackEntry>>,
    sel_window: usize,
    preset_name: String,
    presets: Vec<String>,
    msg: String,
    import_path: String,
    packer: Packer,
    cfg: crate::config::Config,
    tracker: Option<std::process::Child>,
    first: bool,
}

const MODULES: [(&str, &str, &str); 6] = [
    ("Internal/Draw/Table", "桌子", "Table"),
    ("Internal/Input/Character", "角色", "Character"),
    ("Internal/Input/HandheldItem", "手持物品", "Handheld item"),
    ("Internal/Input/KPS", "KPS 计数器", "KPS counter"),
    ("Internal/Draw/BCM016", "Bongo Cat Mver 模型", "Bongo Cat Mver model"),
    ("Internal/Draw/BongoCat", "BongoCat 模型", "BongoCat model"),
];

const INPUTS: [(&str, &str, &str); 4] = [
    ("Internal/Input/Keyboard_Mouse", "键鼠输入", "Keyboard & mouse"),
    ("Internal/Input/GameController", "手柄输入", "Game controller"),
    ("Internal/Input/FaceTracking", "面部捕捉", "Face tracking"),
    ("Internal/Input/NetworkInput", "网络输入", "Network input"),
];

const ITEM_TYPES: [&str; 5] = ["Table", "Character", "Handheld Item", "KPS", "Bongo Cat Mver0.1.6"];

fn module_label(m: &str) -> String {
    MODULES
        .iter()
        .chain(INPUTS.iter())
        .find(|x| x.0 == m)
        .map(|x| tr(x.1, x.2).to_string())
        .unwrap_or_else(|| m.to_string())
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for (name, path) in [("msyh", "C:/Windows/Fonts/msyh.ttc"), ("simhei", "C:/Windows/Fonts/simhei.ttf")] {
        if let Ok(b) = std::fs::read(path) {
            fonts.font_data.insert(name.into(), egui::FontData::from_owned(b));
            for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.entry(fam).or_default().push(name.into());
            }
            break;
        }
    }
    ctx.set_fonts(fonts);
}

impl App {
    fn new(cc: &eframe::CreationContext) -> Self {
        setup_fonts(&cc.egui_ctx);
        let ctx = cc.egui_ctx.clone();
        let _ = engine::UI_WAKE.set(Box::new(move || ctx.request_repaint()));
        Self {
            tab: Tab::Scene,
            packs: HashMap::new(),
            sel_window: 0,
            preset_name: String::new(),
            presets: preset::list().into_iter().map(|p| p.0).collect(),
            msg: String::new(),
            packer: Packer {
                src: String::new(),
                item_type: 1,
                title_zh: String::new(),
                title_en: String::new(),
                desc: String::new(),
                provider: String::new(),
                out_name: String::new(),
                result: String::new(),
            },
            cfg: crate::config::get(),
            tracker: None,
            first: true,
            import_path: String::new(),
        }
    }

    fn packs_for(&mut self, module: &str) -> &Vec<PackEntry> {
        self.packs.entry(module.to_string()).or_insert_with(|| {
            let lang = crate::config::get().language;
            crate::config::list_packs(module)
                .into_iter()
                .map(|p| {
                    let file = p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                    let title = crate::pack::Pack::open(&p).map(|pk| pk.info().title(&lang)).unwrap_or_default();
                    let workshop = !p.starts_with(crate::config::resources_dir());
                    PackEntry { file, title, workshop }
                })
                .collect()
        })
    }
}

// ------------------------------------------------------------------ small JSON widgets

fn num(ui: &mut egui::Ui, v: &mut Value, def: f64, speed: f64, range: std::ops::RangeInclusive<f64>) -> bool {
    let mut x = v.as_f64().unwrap_or(def);
    let r = ui.add(egui::DragValue::new(&mut x).speed(speed).range(range));
    if r.changed() {
        *v = if v.is_i64() || v.is_u64() { json!(x.round() as i64) } else { json!(x) };
        true
    } else {
        false
    }
}

fn int(ui: &mut egui::Ui, v: &mut Value, def: i64) -> bool {
    let mut x = v.as_f64().map(|f| f as i64).unwrap_or(def);
    if ui.add(egui::DragValue::new(&mut x).speed(1.0)).changed() {
        *v = json!(x);
        true
    } else {
        false
    }
}

fn check(ui: &mut egui::Ui, v: &mut Value, def: bool, label: &str) -> bool {
    let mut b = v.as_bool().unwrap_or(def);
    if ui.checkbox(&mut b, label).changed() {
        *v = json!(b);
        true
    } else {
        false
    }
}

fn state_combo(ui: &mut egui::Ui, id: impl std::hash::Hash, v: &mut Value) -> bool {
    let cur = v.as_str().unwrap_or("Normal").to_string();
    let mut changed = false;
    let label = |s: &str| match s {
        "Hide" => tr("隐藏", "Hidden"),
        "Disabled" => tr("禁用", "Disabled"),
        _ => tr("正常", "Normal"),
    };
    egui::ComboBox::from_id_salt(id).selected_text(label(&cur)).width(70.0).show_ui(ui, |ui| {
        for s in ["Normal", "Hide", "Disabled"] {
            if ui.selectable_label(cur == s, label(s)).clicked() && cur != s {
                *v = json!(s);
                changed = true;
            }
        }
    });
    changed
}

// ------------------------------------------------------------------ app

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // close button hides to tray; tray "exit" quits
        let quitting = engine::shared().quit;
        if ctx.input(|i| i.viewport().close_requested()) && !quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        if quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        {
            let mut s = engine::shared();
            if s.show_ui {
                s.show_ui = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            s.want_bus = self.tab == Tab::Log;
        }
        if self.first {
            self.first = false;
            self.preset_name = engine::shared().doc["PresetInfo"]["Name"].as_str().unwrap_or("").to_string();
        }

        let mut doc = engine::shared().doc.clone();
        let mut changed = false;

        egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
            ui.horizontal(|ui| {
                for (t, zh, en) in [
                    (Tab::Scene, "窗口与模型", "Windows & models"),
                    (Tab::Input, "输入", "Input"),
                    (Tab::Presets, "预设", "Presets"),
                    (Tab::Settings, "设置", "Settings"),
                    (Tab::Packer, "打包工具", "Pack tool"),
                    (Tab::Log, "状态", "Status"),
                ] {
                    ui.selectable_value(&mut self.tab, t, tr(zh, en));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let s = engine::shared();
                    ui.label(format!("{:.0} fps  KPS {:.1}", s.fps, s.kps));
                });
            });
        });
        if !self.msg.is_empty() {
            egui::TopBottomPanel::bottom("msg").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(&self.msg);
                    if ui.small_button("x").clicked() {
                        self.msg.clear();
                    }
                });
            });
        }
        // drop a Bongo Cat folder / zip / config.json anywhere on the window to import it
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        for p in dropped {
            changed |= self.do_import(&p, &mut doc);
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.tab {
                Tab::Scene => changed |= self.scene_tab(ui, &mut doc),
                Tab::Input => changed |= self.input_tab(ui, &mut doc),
                Tab::Presets => changed |= self.presets_tab(ui, &mut doc),
                Tab::Settings => changed |= self.settings_tab(ui, &mut doc),
                Tab::Packer => self.packer_tab(ui),
                Tab::Log => self.log_tab(ui),
            });
        });

        if changed {
            let mut s = engine::shared();
            s.doc = doc;
            s.gen += 1;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
}

impl App {
    fn scene_tab(&mut self, ui: &mut egui::Ui, doc: &mut Value) -> bool {
        let mut changed = false;
        let status = engine::shared().status.clone();
        let nwin = doc["Windows"].as_array().map(|a| a.len()).unwrap_or(0);
        ui.horizontal(|ui| {
            ui.label(tr("窗口：", "Window:"));
            for i in 0..nwin {
                let name = doc["Windows"][i]["Window"]["Name"].as_str().unwrap_or("?").to_string();
                ui.selectable_value(&mut self.sel_window, i, name);
            }
            if ui.button(tr("+ 新窗口", "+ Window")).clicked() {
                let n = format!("{} {}", tr("窗口", "Window"), nwin + 1);
                doc["Windows"].as_array_mut().unwrap().push(json!({"DrawObjs": [], "Window": preset::default_window(&n)}));
                self.sel_window = nwin;
                changed = true;
            }
        });
        if nwin == 0 {
            return changed;
        }
        self.sel_window = self.sel_window.min(nwin - 1);
        let wi = self.sel_window;
        ui.separator();
        let mut remove_window = false;
        {
            let w = &mut doc["Windows"][wi]["Window"];
            egui::Grid::new("win").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label(tr("名称", "Name"));
                let mut name = w["Name"].as_str().unwrap_or("").to_string();
                if ui.text_edit_singleline(&mut name).changed() {
                    w["Name"] = json!(name);
                    changed = true;
                }
                ui.end_row();
                ui.label(tr("位置", "Position"));
                ui.horizontal(|ui| {
                    changed |= int(ui, &mut w["Pos"][0], 200);
                    changed |= int(ui, &mut w["Pos"][1], 200);
                });
                ui.end_row();
                ui.label(tr("大小", "Size"));
                ui.horizontal(|ui| {
                    let ar = (preset::f(&w["AspectRatio"][0], 4.0), preset::f(&w["AspectRatio"][1], 3.0));
                    let mut wd = preset::i(&w["Size"][0], 760);
                    if ui.add(egui::DragValue::new(&mut wd).range(32..=8000)).changed() {
                        w["Size"] = json!([wd, (wd as f32 * ar.1 / ar.0).round() as i32]);
                        changed = true;
                    }
                    ui.label(format!("× {}", preset::i(&w["Size"][1], 570)));
                });
                ui.end_row();
                ui.label(tr("宽高比", "Aspect ratio"));
                ui.horizontal(|ui| {
                    let c1 = int(ui, &mut w["AspectRatio"][0], 4);
                    ui.label(":");
                    let c2 = int(ui, &mut w["AspectRatio"][1], 3);
                    if c1 || c2 {
                        let ar = (preset::f(&w["AspectRatio"][0], 4.0).max(1.0), preset::f(&w["AspectRatio"][1], 3.0).max(1.0));
                        let wd = preset::i(&w["Size"][0], 760);
                        w["Size"] = json!([wd, (wd as f32 * ar.1 / ar.0).round() as i32]);
                        changed = true;
                    }
                });
                ui.end_row();
                ui.label(tr("不透明度", "Opacity"));
                let mut op = preset::f(&w["Opacity"], 1.0);
                if ui.add(egui::Slider::new(&mut op, 0.0..=1.0)).changed() {
                    w["Opacity"] = json!(op);
                    changed = true;
                }
                ui.end_row();
                ui.label(tr("状态", "State"));
                ui.horizontal(|ui| {
                    changed |= state_combo(ui, "winstate", &mut w["State"]);
                    if nwin > 1 && ui.button(tr("删除窗口", "Delete window")).clicked() {
                        remove_window = true;
                    }
                });
                ui.end_row();
            });
        }
        if remove_window {
            doc["Windows"].as_array_mut().unwrap().remove(wi);
            self.sel_window = 0;
            return true;
        }

        ui.separator();
        ui.heading(tr("绘制对象（从下往上绘制）", "Draw objects (drawn bottom to top)"));
        let nobj = doc["Windows"][wi]["DrawObjs"].as_array().map(|a| a.len()).unwrap_or(0);
        let mut action: Option<(usize, i32)> = None; // (index, -1 up / +1 down / 0 delete)
        for oi in 0..nobj {
            let module = doc["Windows"][wi]["DrawObjs"][oi]["AppRelated"]["ModulePath"].as_str().unwrap_or("").to_string();
            let o = &mut doc["Windows"][wi]["DrawObjs"][oi];
            let title = format!(
                "{} — {}",
                o["AppRelated"]["ObjName"].as_str().unwrap_or(""),
                o["ObjSettings"]["PackFile"].as_str().unwrap_or("")
            );
            let st = status.get(wi).and_then(|s| s.get(oi)).cloned();
            egui::CollapsingHeader::new(title).id_salt(("obj", wi, oi)).default_open(nobj <= 3).show(ui, |ui| {
                match &st {
                    Some(Err(e)) => {
                        ui.colored_label(egui::Color32::LIGHT_RED, e);
                    }
                    Some(Ok(s)) => {
                        ui.weak(format!("{} · {}", module_label(&module), s));
                    }
                    None => {}
                }
                egui::Grid::new(("objg", wi, oi)).num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label(tr("名称", "Name"));
                    let mut name = o["AppRelated"]["ObjName"].as_str().unwrap_or("").to_string();
                    if ui.text_edit_singleline(&mut name).changed() {
                        o["AppRelated"]["ObjName"] = json!(name);
                        changed = true;
                    }
                    ui.end_row();
                    ui.label(tr("资源包", "Pack"));
                    let cur = o["ObjSettings"]["PackFile"].as_str().unwrap_or("").to_string();
                    let entries = self.packs_for(&module);
                    let cur_title = entries.iter().find(|e| e.file == cur).map(|e| e.title.clone()).unwrap_or_default();
                    let mut pick: Option<(String, bool)> = None;
                    egui::ComboBox::from_id_salt(("pack", wi, oi))
                        .selected_text(if cur_title.is_empty() { cur.clone() } else { format!("{cur_title} ({cur})") })
                        .width(320.0)
                        .show_ui(ui, |ui| {
                            for e in entries.iter() {
                                let label = format!("{}{} ({})", if e.workshop { "[W] " } else { "" }, e.title, e.file);
                                if ui.selectable_label(e.file == cur, label).clicked() {
                                    pick = Some((e.file.clone(), e.workshop));
                                }
                            }
                        });
                    if let Some((f, ws)) = pick {
                        o["ObjSettings"]["PackFile"] = json!(f);
                        o["ObjSettings"]["IsWorkshopItem"] = json!(ws);
                        if module == "Internal/Input/HandheldItem" {
                            o["ObjSettings"]["modelFile"] = json!(f);
                        }
                        changed = true;
                    }
                    ui.end_row();
                    let a = &mut o["AppRelated"];
                    ui.label(tr("偏移", "Offset"));
                    ui.horizontal(|ui| {
                        changed |= int(ui, &mut a["Offset"][0], 0);
                        changed |= int(ui, &mut a["Offset"][1], 0);
                    });
                    ui.end_row();
                    ui.label(tr("缩放", "Scale"));
                    ui.horizontal(|ui| {
                        changed |= num(ui, &mut a["Scale"][0], 1.0, 0.01, 0.05..=10.0);
                        changed |= num(ui, &mut a["Scale"][1], 1.0, 0.01, 0.05..=10.0);
                    });
                    ui.end_row();
                    ui.label(tr("不透明度", "Opacity"));
                    let mut op = preset::f(&a["Opacity"], 1.0);
                    if ui.add(egui::Slider::new(&mut op, 0.0..=1.0)).changed() {
                        a["Opacity"] = json!(op);
                        changed = true;
                    }
                    ui.end_row();
                    ui.label(tr("状态", "State"));
                    changed |= state_combo(ui, ("ostate", wi, oi), &mut a["State"]);
                    ui.end_row();
                    if module == "Internal/Input/Character" {
                        ui.label("");
                        changed |= check(ui, &mut o["ObjSettings"]["LookAtMouse"], true, tr("脸和眼睛朝向鼠标", "Face & eyes follow the mouse"));
                        ui.end_row();
                    }
                    if module == "Internal/Draw/BCM016" {
                        let s = &mut o["ObjSettings"];
                        ui.label(tr("模式", "Mode"));
                        ui.horizontal(|ui| {
                            let cur = s["BCMMode"].as_i64().unwrap_or(0);
                            for (n, zh, en) in [(0, "按资源包", "Pack default"), (1, "标准", "Standard"), (2, "键盘", "Keyboard"), (3, "手柄", "Gamepad")] {
                                if ui.radio(cur == n, tr(zh, en)).clicked() && cur != n {
                                    if n == 0 {
                                        if let Some(m) = s.as_object_mut() {
                                            m.remove("BCMMode");
                                        }
                                    } else {
                                        s["BCMMode"] = json!(n);
                                    }
                                    changed = true;
                                }
                            }
                        });
                        ui.end_row();
                        ui.label("Live2D");
                        ui.horizontal(|ui| {
                            let cur = s["BCMUseL2D"].as_bool();
                            for (v, zh, en) in [(None, "按资源包", "Pack default"), (Some(true), "使用 Live2D", "Live2D"), (Some(false), "图片模式", "Images")] {
                                if ui.radio(cur == v, tr(zh, en)).clicked() && cur != v {
                                    match v {
                                        None => {
                                            if let Some(m) = s.as_object_mut() {
                                                m.remove("BCMUseL2D");
                                            }
                                        }
                                        Some(b) => s["BCMUseL2D"] = json!(b),
                                    }
                                    changed = true;
                                }
                            }
                        });
                        ui.end_row();
                    }
                    if module == "Internal/Input/HandheldItem" {
                        let s = &mut o["ObjSettings"];
                        ui.label(tr("主题色", "Theme colour"));
                        ui.horizontal(|ui| {
                            let mut c = [
                                preset::i(&s["color"][0], 0) as u8,
                                preset::i(&s["color"][1], 255) as u8,
                                preset::i(&s["color"][2], 255) as u8,
                            ];
                            if ui.color_edit_button_srgb(&mut c).changed() {
                                s["color"] = json!([c[0], c[1], c[2]]);
                                changed = true;
                            }
                            changed |= check(ui, &mut s["colorEffect"], false, tr("彩虹渐变", "Rainbow"));
                            ui.label(tr("周期(秒)", "Period (s)"));
                            changed |= num(ui, &mut s["colorEffectPeriod"], 30.0, 0.5, 0.5..=600.0);
                        });
                        ui.end_row();
                    }
                });
                ui.horizontal(|ui| {
                    if ui.small_button("▲").clicked() {
                        action = Some((oi, -1));
                    }
                    if ui.small_button("▼").clicked() {
                        action = Some((oi, 1));
                    }
                    if ui.small_button(tr("删除", "Remove")).clicked() {
                        action = Some((oi, 0));
                    }
                });
            });
        }
        if let Some((i, d)) = action {
            let a = doc["Windows"][wi]["DrawObjs"].as_array_mut().unwrap();
            match d {
                0 => {
                    a.remove(i);
                }
                -1 if i > 0 => a.swap(i, i - 1),
                1 if i + 1 < a.len() => a.swap(i, i + 1),
                _ => {}
            }
            changed = true;
        }
        ui.horizontal(|ui| {
            ui.label(tr("添加：", "Add:"));
            for (m, zh, en) in MODULES {
                if ui.button(tr(zh, en)).clicked() {
                    let first = self.packs_for(m).first().map(|e| e.file.clone()).unwrap_or_default();
                    doc["Windows"][wi]["DrawObjs"].as_array_mut().unwrap().push(preset::default_drawobj(m, tr(zh, en), &first));
                    changed = true;
                }
            }
        });
        if ui.button(tr("刷新资源列表", "Rescan packs")).clicked() {
            self.packs.clear();
        }
        let _ = Kind::of("");
        changed
    }

    fn input_tab(&mut self, ui: &mut egui::Ui, doc: &mut Value) -> bool {
        let mut changed = false;
        ui.heading(tr("输入对象", "Input objects"));
        let n = doc["InputObjs"].as_array().map(|a| a.len()).unwrap_or(0);
        let mut remove = None;
        for i in 0..n {
            let o = &mut doc["InputObjs"][i];
            let module = o["AppRelated"]["ModulePath"].as_str().unwrap_or("").to_string();
            ui.group(|ui| {
                ui.horizontal(|ui| {
                    ui.strong(module_label(&module));
                    changed |= state_combo(ui, ("istate", i), &mut o["AppRelated"]["State"]);
                    if ui.small_button(tr("删除", "Remove")).clicked() {
                        remove = Some(i);
                    }
                });
                let s = &mut o["ObjSettings"];
                match module.as_str() {
                    "Internal/Input/GameController" => {
                        ui.horizontal(|ui| {
                            ui.label(tr("摇杆死区", "Stick deadzone"));
                            changed |= num(ui, &mut s["Deadband_GP"], 0.12, 0.01, 0.0..=0.9);
                            ui.label(tr("扳机死区", "Trigger deadzone"));
                            changed |= num(ui, &mut s["Deadband_GP_trigger"], 0.12, 0.01, 0.0..=0.9);
                        });
                    }
                    "Internal/Input/FaceTracking" => {
                        ui.horizontal(|ui| {
                            ui.label(tr("OpenSeeFace 端口", "OpenSeeFace port"));
                            changed |= int(ui, &mut s["Port"], 11573);
                            ui.label(tr("摄像头", "Camera"));
                            changed |= int(ui, &mut s["Camera"], 0);
                            ui.label("FPS");
                            changed |= int(ui, &mut s["Fps"], 30);
                        });
                        ui.horizontal(|ui| {
                            let conn = crate::osf::connected();
                            ui.label(if conn { tr("● 已连接", "● receiving") } else { tr("○ 无数据", "○ no data") });
                            if ui.button(tr("启动追踪器", "Start tracker")).clicked() {
                                match crate::osf::launch_tracker(preset::i(&s["Camera"], 0), preset::i(&s["Fps"], 30), preset::i(&s["Port"], 11573) as u16) {
                                    Ok(c) => self.tracker = Some(c),
                                    Err(e) => self.msg = format!("{e:#}"),
                                }
                            }
                            if ui.button(tr("重新校准", "Recalibrate")).clicked() {
                                crate::osf::recalibrate();
                            }
                        });
                    }
                    "Internal/Input/NetworkInput" => {
                        ui.horizontal(|ui| {
                            let mut send = s["Mode"].as_str() == Some("Send");
                            if ui.radio_value(&mut send, false, tr("接收", "Receive")).changed()
                                | ui.radio_value(&mut send, true, tr("发送", "Send")).changed()
                            {
                                s["Mode"] = json!(if send { "Send" } else { "Receive" });
                                changed = true;
                            }
                            if send {
                                ui.label("IP");
                                let mut ip = s["IP"].as_str().unwrap_or("127.0.0.1").to_string();
                                if ui.text_edit_singleline(&mut ip).changed() {
                                    s["IP"] = json!(ip);
                                    changed = true;
                                }
                            }
                            ui.label(tr("端口", "Port"));
                            changed |= int(ui, &mut s["Port"], 11451);
                            ui.label(if crate::net::connected() { "●" } else { "○" });
                        });
                    }
                    _ => {}
                }
            });
        }
        if let Some(i) = remove {
            doc["InputObjs"].as_array_mut().unwrap().remove(i);
            changed = true;
        }
        ui.horizontal(|ui| {
            ui.label(tr("添加：", "Add:"));
            for (m, zh, en) in INPUTS {
                if ui.button(tr(zh, en)).clicked() {
                    doc["InputObjs"].as_array_mut().unwrap().push(preset::default_inputobj(m, tr(zh, en)));
                    changed = true;
                }
            }
        });
        ui.separator();
        ui.heading(tr("鼠标", "Mouse"));
        let m = &mut doc["AppSettings"]["Mouse"];
        egui::Grid::new("mouse").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label(tr("捕捉范围", "Catch area"));
            ui.horizontal(|ui| {
                let all = m["MouseCatchArea"].as_str() == Some("AllScreens");
                if ui.radio(all, tr("所有屏幕", "All screens")).clicked() && !all {
                    m["MouseCatchArea"] = json!("AllScreens");
                    changed = true;
                }
                if ui.radio(!all, tr("自定义区域", "Custom area")).clicked() && all {
                    let a = if m["MousePartialArea"].is_array() { m["MousePartialArea"].clone() } else { json!([0, 0, 1920, 1080]) };
                    m["MouseCatchArea"] = a.clone();
                    m["MousePartialArea"] = a;
                    changed = true;
                }
            });
            ui.end_row();
            if m["MouseCatchArea"].is_array() {
                ui.label("x, y, w, h");
                ui.horizontal(|ui| {
                    for k in 0..4 {
                        if int(ui, &mut m["MouseCatchArea"][k], 0) {
                            m["MousePartialArea"] = m["MouseCatchArea"].clone();
                            changed = true;
                        }
                    }
                });
                ui.end_row();
            }
            ui.label(tr("模式", "Mode"));
            ui.horizontal(|ui| {
                let mv = m["MouseInput"].as_str().unwrap_or("Move") == "Move";
                if ui.radio(mv, tr("跟随位置", "Absolute position")).clicked() && !mv {
                    m["MouseInput"] = json!("Move");
                    changed = true;
                }
                if ui.radio(!mv, tr("相对移动", "Relative movement")).clicked() && mv {
                    m["MouseInput"] = json!("Relative");
                    changed = true;
                }
            });
            ui.end_row();
            ui.label(tr("速度", "Speed"));
            changed |= num(ui, &mut m["MouseSpeed"], 1.0, 0.01, 0.05..=10.0);
            ui.end_row();
            ui.label("");
            changed |= check(ui, &mut m["MouseInvertX"], false, tr("水平翻转", "Invert X"));
            ui.end_row();
        });
        changed
    }

    /// Import a customised Bongo Cat and add it to the scene in a new window.
    fn do_import(&mut self, path: &std::path::Path, doc: &mut Value) -> bool {
        match crate::import::import_all(path) {
            Ok(list) => {
                let (mut ok, mut failed) = (Vec::new(), Vec::new());
                for r in list {
                    match r {
                        Ok(imp) => {
                            // at most 4 new windows at once; the rest stay in the pack list
                            if ok.len() < 4 {
                                crate::import::add_to_scene(doc, &imp, ok.len());
                            }
                            crate::engine::log(format!("imported {} \"{}\" -> {}", imp.kind, imp.title, imp.pack.display()));
                            ok.push(imp.title);
                        }
                        Err(e) => failed.push(format!("{e:#}")),
                    }
                }
                self.packs.clear();
                if !ok.is_empty() {
                    self.sel_window = doc["Windows"].as_array().map(|a| a.len().saturating_sub(1)).unwrap_or(0);
                }
                self.msg = format!("{} {}: {}", tr("已导入", "Imported"), ok.len(), ok.join(", "));
                if !failed.is_empty() {
                    self.msg += &format!("  |  {} {}: {}", tr("失败", "failed"), failed.len(), failed.join("; "));
                }
                !ok.is_empty()
            }
            Err(e) => {
                self.msg = format!("{}: {e:#}", tr("导入失败", "Import failed"));
                false
            }
        }
    }

    fn presets_tab(&mut self, ui: &mut egui::Ui, doc: &mut Value) -> bool {
        let mut changed = false;
        ui.heading(tr("一键导入 Bongo Cat", "Import a Bongo Cat"));
        ui.label(tr(
            "把自定义过的 Bongo Cat Mver、bongocat-osu 或 BongoCat（vladelaina）的模型文件夹 / .zip / config.json 拖到这个窗口上，或在下面填路径。\
             模型、桌子（背景）、鼠标/数位板、爪子、表情和音效会一起打包成一个资源，并放进一个新窗口。",
            "Drop a customised Bongo Cat Mver, bongocat-osu or BongoCat (vladelaina) model folder / .zip / config.json onto this window, or enter its path. \
             Model, table (background), mouse/tablet, paws, emoticons and sounds are packed together and added in a new window.",
        ));
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.import_path).desired_width(420.0).hint_text("D:\\BongoCat\\my_cat  /  my_cat.zip"));
            if ui.button(tr("导入", "Import")).clicked() && !self.import_path.trim().is_empty() {
                let p = PathBuf::from(self.import_path.trim().trim_matches('"'));
                changed |= self.do_import(&p, doc);
            }
        });
        ui.separator();
        ui.label(format!("{}: {}", tr("预设目录", "Preset folder"), crate::config::presets_dir().display()));
        ui.horizontal(|ui| {
            ui.label(tr("名称", "Name"));
            ui.text_edit_singleline(&mut self.preset_name);
            if ui.button(tr("保存", "Save")).clicked() && !self.preset_name.trim().is_empty() {
                let name = self.preset_name.trim().to_string();
                doc["PresetInfo"]["Name"] = json!(name);
                doc["PresetInfo"]["GenerateTime"] = json!(preset::now_stamp());
                let p = preset::path_of(&name);
                if p.exists() {
                    let _ = std::fs::copy(&p, p.with_extension("bak.json"));
                }
                match preset::save(&name, doc) {
                    Ok(()) => self.msg = format!("{} {}", tr("已保存", "Saved"), p.display()),
                    Err(e) => self.msg = format!("{e:#}"),
                }
                self.presets = preset::list().into_iter().map(|p| p.0).collect();
                changed = true;
            }
            if ui.button(tr("初始设置", "Defaults")).clicked() {
                *doc = preset::initial();
                changed = true;
            }
        });
        ui.separator();
        let mut load = None;
        let mut fav_toggle = None;
        for (name, j) in preset::list() {
            ui.horizontal(|ui| {
                let fav = j["PresetInfo"]["Favorite"].as_bool().unwrap_or(false);
                if ui.small_button(if fav { "★" } else { "☆" }).clicked() {
                    fav_toggle = Some((name.clone(), j.clone(), !fav));
                }
                let objs: Vec<String> = j["Windows"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|w| w["DrawObjs"].as_array().cloned().unwrap_or_default())
                    .map(|o| o["ObjSettings"]["PackFile"].as_str().unwrap_or("").trim_end_matches(".pack").to_string())
                    .collect();
                if ui.button(tr("载入", "Load")).clicked() {
                    load = Some((name.clone(), j.clone()));
                }
                ui.label(&name);
                ui.weak(objs.join(", "));
            });
        }
        if let Some((n, j, f)) = fav_toggle {
            let mut j = j;
            j["PresetInfo"]["Favorite"] = json!(f);
            let _ = preset::save(&n, &j);
        }
        if let Some((n, j)) = load {
            *doc = j;
            self.preset_name = n;
            self.sel_window = 0;
            changed = true;
        }
        let _ = &self.presets;
        changed
    }

    fn settings_tab(&mut self, ui: &mut egui::Ui, doc: &mut Value) -> bool {
        let mut changed = false;
        ui.heading(tr("窗口", "Windows"));
        let w = &mut doc["AppSettings"]["Window"];
        changed |= check(ui, &mut w["WindowLock"], false, tr("锁定窗口（鼠标穿透，可从托盘解锁）", "Lock windows (click-through; unlock from tray)"));
        changed |= check(ui, &mut w["WindowBorder"], true, tr("显示边框（可拖动边缘缩放）", "Show border (drag edges to resize)"));
        let mut top = w["WindowTop"].as_str().unwrap_or("No") != "No";
        if ui.checkbox(&mut top, tr("窗口置顶", "Always on top")).changed() {
            w["WindowTop"] = json!(if top { "Yes" } else { "No" });
            changed = true;
        }
        ui.horizontal(|ui| {
            ui.label(tr("音量", "Volume"));
            let mut v = preset::f(&doc["AppSettings"]["Sound"]["Volume"], 50.0);
            if ui.add(egui::Slider::new(&mut v, 0.0..=100.0)).changed() {
                doc["AppSettings"]["Sound"]["Volume"] = json!(v);
                changed = true;
            }
        });
        ui.separator();
        ui.heading(tr("程序", "Application"));
        let c = &mut self.cfg;
        let mut cfg_changed = false;
        egui::Grid::new("cfg").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label(tr("语言", "Language"));
            ui.horizontal(|ui| {
                cfg_changed |= ui.radio_value(&mut c.language, "zh_CN".to_string(), "简体中文").changed();
                cfg_changed |= ui.radio_value(&mut c.language, "en_US".to_string(), "English").changed();
            });
            ui.end_row();
            ui.label(tr("帧率上限", "Frame-rate cap"));
            cfg_changed |= ui.add(egui::DragValue::new(&mut c.fps_limit).range(5..=240)).changed();
            ui.end_row();
            ui.label(tr("空闲帧率", "Idle frame rate"));
            ui.horizontal(|ui| {
                cfg_changed |= ui.add(egui::DragValue::new(&mut c.fps_idle).range(5..=240)).changed();
                ui.label(tr("无输入秒数", "after idle seconds"));
                cfg_changed |= ui.add(egui::DragValue::new(&mut c.idle_after).range(0.5..=600.0)).changed();
            });
            ui.end_row();
            ui.label(tr("数据文件夹", "Data folder"));
            ui.horizontal(|ui| {
                let d = crate::config::data_dir();
                ui.monospace(d.display().to_string());
                if ui.small_button(tr("打开", "Open")).clicked() {
                    let _ = std::process::Command::new("explorer.exe").arg(&d).spawn();
                }
            });
            ui.end_row();
            ui.label("facetracker.exe");
            let mut s = c.facetracker.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
            if ui
                .add(egui::TextEdit::singleline(&mut s).desired_width(380.0).hint_text(tr("OpenSeeFace 追踪器（可选）", "OpenSeeFace tracker (optional)")))
                .changed()
            {
                c.facetracker = (!s.is_empty()).then(|| PathBuf::from(&s));
                cfg_changed = true;
            }
            ui.end_row();
            ui.label("Live2DCubismCore.dll");
            let mut s = c.core_dll.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
            if ui
                .add(egui::TextEdit::singleline(&mut s).desired_width(380.0).hint_text(tr("自动检测", "auto-detect")))
                .changed()
            {
                c.core_dll = (!s.is_empty()).then(|| PathBuf::from(&s));
                cfg_changed = true;
            }
            ui.end_row();
            ui.label("");
            if ui.checkbox(&mut c.start_on_boot, tr("开机启动", "Start with Windows")).changed() {
                set_autostart(c.start_on_boot);
                cfg_changed = true;
            }
            ui.end_row();
            ui.label("");
            cfg_changed |= ui.checkbox(&mut c.taskbar_icon, tr("在任务栏显示窗口（重启生效）", "Show windows on taskbar (restart)")).changed();
            ui.end_row();
            ui.label("");
            if ui.checkbox(&mut c.vcam, tr("虚拟摄像头（第 1 个窗口 → “PawDesk Camera”）", "Virtual camera (window 1 → \"PawDesk Camera\")")).changed() {
                crate::vcam::set_enabled(c.vcam);
                cfg_changed = true;
            }
            ui.end_row();
            ui.label("");
            ui.horizontal(|ui| {
                let mut on = c.vcam_bg.is_some();
                if ui.checkbox(&mut on, tr("透明处填充背景色", "Fill transparent areas with")).changed() {
                    c.vcam_bg = if on { Some([0, 255, 0]) } else { None };
                    crate::vcam::set_background(c.vcam_bg);
                    cfg_changed = true;
                }
                if let Some(bg) = c.vcam_bg.as_mut() {
                    if ui.color_edit_button_srgb(bg).changed() {
                        crate::vcam::set_background(Some(*bg));
                        cfg_changed = true;
                    }
                }
            });
            ui.end_row();
            ui.label("");
            ui.horizontal(|ui| {
                let inst = crate::vcam::installed();
                ui.label(if inst { tr("● 摄像头组件已安装", "● camera component installed") } else { tr("○ 摄像头组件未安装", "○ camera component not installed") });
                if ui.button(if inst { tr("重新安装", "Reinstall") } else { tr("安装虚拟摄像头（需管理员）", "Install camera (admin)") }).clicked() {
                    crate::vcam::install(false);
                }
                if inst && ui.button(tr("卸载", "Uninstall")).clicked() {
                    crate::vcam::install(true);
                }
                if ui.button(tr("重新连接", "Reconnect")).clicked() {
                    crate::vcam::restart();
                }
            });
            ui.end_row();
            let st = crate::vcam::status();
            if !st.is_empty() {
                ui.label("");
                ui.weak(st);
                ui.end_row();
            }
        });
        if cfg_changed {
            crate::config::set(self.cfg.clone());
        }
        ui.weak(format!(
            "Cubism Core: {}",
            crate::cubism::core::loaded_from().map(|p| p.display().to_string()).unwrap_or_else(|| tr("未加载", "not loaded").into())
        ));
        changed
    }

    fn packer_tab(&mut self, ui: &mut egui::Ui) {
        let p = &mut self.packer;
        ui.label(tr(
            "把一个包含 Live2D 模型（*.model3.json 及其文件）的文件夹打包成 PawDesk 的 .pack（与 CatTuber 格式兼容）。",
            "Pack a folder containing a Live2D model (*.model3.json and its files) into a PawDesk .pack (CatTuber-compatible format).",
        ));
        egui::Grid::new("packer").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label(tr("模型文件夹", "Model folder"));
            ui.add(egui::TextEdit::singleline(&mut p.src).desired_width(380.0));
            ui.end_row();
            ui.label(tr("类型", "Type"));
            egui::ComboBox::from_id_salt("ptype").selected_text(ITEM_TYPES[p.item_type]).show_ui(ui, |ui| {
                for (i, t) in ITEM_TYPES.iter().enumerate() {
                    ui.selectable_value(&mut p.item_type, i, *t);
                }
            });
            ui.end_row();
            ui.label(tr("中文标题", "Chinese title"));
            ui.text_edit_singleline(&mut p.title_zh);
            ui.end_row();
            ui.label(tr("英文标题", "English title"));
            ui.text_edit_singleline(&mut p.title_en);
            ui.end_row();
            ui.label(tr("描述", "Description"));
            ui.text_edit_multiline(&mut p.desc);
            ui.end_row();
            ui.label(tr("作者", "Author"));
            ui.text_edit_singleline(&mut p.provider);
            ui.end_row();
            ui.label(tr("输出文件名", "Output file name"));
            ui.text_edit_singleline(&mut p.out_name);
            ui.end_row();
        });
        if ui.button(tr("打包", "Build pack")).clicked() {
            p.result = match build_pack(p) {
                Ok(path) => format!("{} {}", tr("已生成", "Written"), path.display()),
                Err(e) => format!("{e:#}"),
            };
            self.packs.clear();
        }
        ui.label(&self.packer.result);
    }

    fn log_tab(&mut self, ui: &mut egui::Ui) {
        let s = engine::shared();
        ui.heading(tr("日志", "Log"));
        for l in s.log.iter().rev().take(50) {
            ui.monospace(l);
        }
        ui.separator();
        ui.heading(tr("参数总线", "Parameter bus"));
        egui::Grid::new("bus").num_columns(2).striped(true).show(ui, |ui| {
            for (k, v) in &s.bus {
                ui.monospace(k);
                ui.monospace(format!("{v:.3}"));
                ui.end_row();
            }
        });
    }
}

fn build_pack(p: &Packer) -> anyhow::Result<PathBuf> {
    let src = PathBuf::from(p.src.trim());
    if !src.is_dir() {
        anyhow::bail!("folder not found: {}", src.display());
    }
    let mut files = Vec::new();
    fn walk(base: &std::path::Path, d: &std::path::Path, out: &mut Vec<(String, Vec<u8>)>) -> anyhow::Result<()> {
        for e in std::fs::read_dir(d)? {
            let e = e?;
            let p = e.path();
            if p.is_dir() {
                walk(base, &p, out)?;
            } else {
                let rel = p.strip_prefix(base)?.to_string_lossy().replace('/', "\\");
                out.push((rel, std::fs::read(&p)?));
            }
        }
        Ok(())
    }
    walk(&src, &src, &mut files)?;
    let has_model = files.iter().any(|(n, _)| n.to_lowercase().ends_with(".model3.json"));
    let is_bcm = p.item_type == 4;
    if !has_model && !is_bcm {
        anyhow::bail!("no .model3.json in folder");
    }
    // CatTuber expects the model under l2dmodel\ (BCM packs keep their own layout)
    if !is_bcm && !files.iter().any(|(n, _)| n.to_lowercase().starts_with("l2dmodel\\")) {
        for f in &mut files {
            f.0 = format!("l2dmodel\\{}", f.0);
        }
    }
    files.retain(|(n, _)| n != "itemdesc");
    let desc = json!({
        "ItemInfo": [
            {"Language": "schinese", "PackTitle": if p.title_zh.is_empty() { &p.title_en } else { &p.title_zh }, "PackDescription": p.desc},
            {"Language": "english", "PackTitle": if p.title_en.is_empty() { &p.title_zh } else { &p.title_en }, "PackDescription": p.desc}
        ],
        "ItemType": ITEM_TYPES[p.item_type],
        "ProviderID": "",
        "ProviderName": p.provider,
        "Version": 2
    });
    files.insert(0, ("itemdesc".into(), serde_json::to_vec_pretty(&desc)?));
    let folder = ["Table", "Character", "HandheldItem", "KPS", "BCM016"][p.item_type];
    let name = if p.out_name.trim().is_empty() {
        src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "model".into())
    } else {
        p.out_name.trim().trim_end_matches(".pack").to_string()
    };
    let dir = crate::config::resources_dir().join(folder);
    std::fs::create_dir_all(&dir)?;
    let out = dir.join(format!("{name}.pack"));
    if out.exists() {
        anyhow::bail!("{} already exists", out.display());
    }
    crate::pack::write_auto(&out, &files)?;
    // copy a mapping JSON (OutputMap...) next to the pack if the folder has one
    for cand in [src.join(format!("{name}.json")), src.join("mapping.json")] {
        if cand.is_file() {
            let _ = std::fs::copy(&cand, out.with_extension("json"));
            break;
        }
    }
    Ok(out)
}

pub fn set_autostart(on: bool) {
    use windows::core::w;
    use windows::Win32::System::Registry::*;
    unsafe {
        let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        if on {
            let exe = std::env::current_exe().map(|p| format!("\"{}\"", p.display())).unwrap_or_default();
            let v: Vec<u16> = exe.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                w!("PawDesk"),
                REG_SZ.0,
                Some(v.as_ptr() as *const _),
                (v.len() * 2) as u32,
            );
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, key, w!("PawDesk"));
        }
    }
}

/// Show the (possibly hidden) settings window from another thread.
pub fn show_native() {
    use windows::core::HSTRING;
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        if let Ok(h) = FindWindowW(None, &HSTRING::from(TITLE)) {
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
        }
    }
}

pub fn run(start_visible: bool) -> eframe::Result<()> {
    let icon = load_icon();
    let mut vp = egui::ViewportBuilder::default().with_inner_size([760.0, 640.0]).with_title(TITLE).with_visible(start_visible);
    if let Some(i) = icon {
        vp = vp.with_icon(i);
    }
    let opts = eframe::NativeOptions { viewport: vp, ..Default::default() };
    eframe::run_native(TITLE, opts, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

fn load_icon() -> Option<egui::IconData> {
    Some(egui::IconData { width: 64, height: 64, rgba: crate::icon::rgba(64) })
}
