mod render;
use render::Renderer;
use smithay_client_toolkit::reexports::{
    calloop::{self, EventLoop, LoopHandle},
    calloop_wayland_source::WaylandSource,
};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers, RepeatInfo},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
};
use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions, TryLockError},
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    time::{Duration, Instant},
};
use walltilted::{
    advance_selection, apply_wallpaper, find_wallpaper, load_selected, matches, save_selected,
    wallpapers, Config, ScrollFilter,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface},
    Connection, QueueHandle,
};

fn main() {
    if let Err(e) = run() {
        eprintln!("walltilted: {e}");
        std::process::exit(1)
    }
}

fn instance_lock() -> Result<Option<File>, Box<dyn std::error::Error>> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is unset")?;
    let mut display_hash = DefaultHasher::new();
    std::env::var_os("WAYLAND_DISPLAY").hash(&mut display_hash);
    let path = PathBuf::from(runtime).join(format!("walltilted-{:016x}.lock", display_hash.finish()));
    let file = OpenOptions::new().write(true).create(true).truncate(false).open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let Some(_instance_lock) = instance_lock()? else {
        return Ok(());
    };
    let cfg = Config::load()?;
    let files = wallpapers(&cfg.wallpaper_dir)?;
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init(&conn)?;
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh)?;
    let shell = LayerShell::bind(&globals, &qh)?;
    let mut event_loop: EventLoop<App> = EventLoop::try_new()?;
    let loop_handle = event_loop.handle();
    let (active_sender, active_receiver) = calloop::channel::channel::<Option<PathBuf>>();
    std::thread::spawn(move || {
        let path = std::process::Command::new("noctalia")
            .args(["msg", "wallpaper-get"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| PathBuf::from(s.trim_end_matches(['\r', '\n'])));
        let _ = active_sender.send(path);
    });
    let redraw_handle = qh.clone();
    loop_handle.insert_source(active_receiver, move |event, _, app: &mut App| {
        if let calloop::channel::Event::Msg(Some(path)) = event {
            if !app.user_interacted {
                if let Some(file_index) = find_wallpaper(&app.files, &path) {
                    if let Some(index) = app.filtered.iter().position(|&i| i == file_index) {
                        app.selected = index;
                        app.offset = index as f32;
                        app.animation_started = None;
                        app.request_redraw(&redraw_handle);
                    }
                }
            }
        }
    })?;
    let output_state = OutputState::new(&globals, &qh);
    let seat_state = SeatState::new(&globals, &qh);
    let (sender, receiver) = calloop::channel::channel::<(usize, u32, Option<image::RgbaImage>)>();
    let thumbnail_qh = qh.clone();
    loop_handle.insert_source(receiver, move |event, _, app: &mut App| {
        if let calloop::channel::Event::Msg(result) = event {
            app.pending_thumbnails.push(result);
            app.request_redraw(&thumbnail_qh);
        }
    })?;
    let mut app = App {
        registry: RegistryState::new(&globals),
        loop_handle: loop_handle.clone(),
        output_state,
        seat_state,
        layer: None,
        renderer: None,
        conn: conn.clone(),
        cfg,
        files,
        filtered: vec![],
        selected: 0,
        offset: 0.,
        width: 1,
        height: 1,
        scale: 2,
        keyboard: None,
        pointer: None,
        exit: false,
        fatal: None,
        search: false,
        query: String::new(),
        message: String::new(),
        sender,
        pending_thumbnails: Vec::new(),
        direction: 1,
        loading: HashSet::new(),
        textures: HashMap::new(),
        failed: HashSet::new(),
        high_failed: HashSet::new(),
        font: cosmic_text::FontSystem::new(),
        swash: cosmic_text::SwashCache::new(),
        animation_started: None,
        animation_duration_ms: 380,
        repeating: false,
        user_interacted: false,
        animation_from: 0.,
        last_click: None,
        configured: false,
        frame_pending: false,
        touchpad_scroll: ScrollFilter::default(),
        scroll_interval_ms: 60,
        intro_started: None,
        closing: None,
        bar_cache: None,
    };
    queue.roundtrip(&mut app)?;
    let output = if let Some(name) = &app.cfg.monitor {
        Some(
            app.output_state
                .outputs()
                .find(|o| app.output_state.info(o).and_then(|i| i.name).as_deref() == Some(name))
                .ok_or_else(|| format!("monitor {name} not found"))?,
        )
    } else {
        None
    };
    let surface = compositor.create_surface(&qh);
    surface.set_buffer_scale(2);
    let layer = shell.create_layer_surface(
        &qh,
        surface,
        Layer::Overlay,
        Some("walltilted"),
        output.as_ref(),
    );
    layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
    layer.set_size(0, 0);
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.commit();
    app.layer = Some(layer);
    app.refilter();
    if let Some(index) = load_selected().and_then(|path| find_wallpaper(&app.files, &path)) {
        app.selected = index;
        app.offset = index as f32;
    }
    WaylandSource::new(conn, queue).insert(loop_handle)?;
    while !app.exit {
        event_loop.dispatch(None, &mut app)?;
    }
    if let Some(index) = app.filtered.get(app.selected) {
        if let Err(e) = save_selected(&app.files[*index]) {
            eprintln!("could not save selection: {e}");
        }
    }
    if let Some(e) = app.fatal.take() {
        return Err(e.into());
    }
    Ok(())
}
struct App {
    registry: RegistryState,
    loop_handle: LoopHandle<'static, App>,
    output_state: OutputState,
    seat_state: SeatState,
    layer: Option<LayerSurface>,
    renderer: Option<Renderer>,
    conn: Connection,
    cfg: Config,
    files: Vec<PathBuf>,
    filtered: Vec<usize>,
    selected: usize,
    offset: f32,
    width: u32,
    height: u32,
    scale: i32,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    exit: bool,
    fatal: Option<String>,
    search: bool,
    query: String,
    message: String,
    sender: calloop::channel::Sender<(usize, u32, Option<image::RgbaImage>)>,
    pending_thumbnails: Vec<(usize, u32, Option<image::RgbaImage>)>,
    direction: i32,
    loading: HashSet<(usize, u32)>,
    textures: HashMap<usize, (glow::Texture, f32, u32, usize)>,
    failed: HashSet<usize>,
    high_failed: HashSet<usize>,
    font: cosmic_text::FontSystem,
    swash: cosmic_text::SwashCache,
    animation_started: Option<Instant>,
    animation_duration_ms: u32,
    repeating: bool,
    user_interacted: bool,
    animation_from: f32,
    last_click: Option<(usize, Instant)>,
    configured: bool,
    frame_pending: bool,
    touchpad_scroll: ScrollFilter,
    scroll_interval_ms: u32,
    intro_started: Option<Instant>,
    closing: Option<(Instant, f32)>,
    bar_cache: Option<(String, u32, glow::Texture)>,
}
impl App {
    fn refilter(&mut self) {
        self.filtered = self
            .files
            .iter()
            .enumerate()
            .filter(|(i, p)| !self.failed.contains(i) && matches(p, &self.query))
            .map(|(i, _)| i)
            .collect();
        self.selected = 0;
        self.offset = 0.;
        self.animation_started = None;
    }
    fn move_by(&mut self, d: i32) {
        self.direction = d.signum();
        // During auto-repeat do not run past undecoded cards. The loader keeps
        // preparing the next cards in this direction; the next repeat resumes
        // as soon as the short look-ahead is ready. Individual taps stay instant.
        if self.repeating && self.filtered.len() > 1 {
            let count = self.filtered.len() as isize;
            let lookahead = (self.filtered.len() - 1).min(3);
            let ready = (1..=lookahead).all(|step| {
                let pos = (self.selected as isize + step as isize * self.direction as isize)
                    .rem_euclid(count) as usize;
                self.textures.contains_key(&self.filtered[pos])
            });
            if !ready {
                return;
            }
        }
        if let Some((selected, correction)) =
            advance_selection(self.selected, d, self.filtered.len())
        {
            self.selected = selected;
            self.offset += correction as f32;
            self.animation_from = self.offset;
            self.animation_duration_ms = if self.repeating {
                self.cfg.animation_ms.min(100)
            } else {
                self.cfg.animation_ms
            };
            self.animation_started = Some(Instant::now());
        }
    }
    fn apply(&mut self) {
        if let Some(i) = self.filtered.get(self.selected) {
            match std::fs::canonicalize(&self.files[*i]).and_then(|p| apply_wallpaper(&p)) {
                Ok(o) if o.status.success() => self.exit = true,
                Ok(o) => {
                    self.message = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    if self.message.is_empty() {
                        self.message = format!("Noctalia завершилась с {}", o.status);
                    }
                }
                Err(e) => self.message = format!("Noctalia: {e}"),
            }
        }
    }
    fn key(&mut self, event: KeyEvent) {
        if self.closing.is_some() {
            return;
        }
        match event.keysym {
            Keysym::Escape => {
                if self.search {
                    self.search = false;
                    self.query.clear();
                    self.refilter()
                } else {
                    let progress = self.intro_started.take().map_or(1., |started| {
                        let t = (started.elapsed().as_secs_f32() / 0.52).min(1.);
                        1. - (1. - t).powi(3)
                    });
                    self.closing = Some((Instant::now(), progress));
                }
            }
            Keysym::space if !self.search => self.apply(),
            Keysym::Return => {
                if self.search {
                    self.search = false
                } else {
                    self.apply()
                }
            }
            Keysym::Left => self.move_by(-1),
            Keysym::Right => self.move_by(1),
            Keysym::BackSpace if self.search => {
                self.query.pop();
                self.refilter()
            }
            _ => {
                if let Some(s) = event.utf8 {
                    if self.search {
                        self.query.push_str(&s);
                        self.refilter()
                    } else {
                        match s.as_str() {
                            "/" => self.search = true,
                            "h" | "a" => self.move_by(-1),
                            "l" | "d" => self.move_by(1),
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    fn request_redraw(&mut self, qh: &QueueHandle<Self>) {
        if self.configured && !self.frame_pending {
            if let Some(layer) = &self.layer {
                layer.wl_surface().frame(qh, layer.wl_surface().clone());
                self.frame_pending = true;
                layer.commit();
            }
        }
    }
    fn redraw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured {
            return;
        }
        let Some(r) = self.renderer.as_ref() else {
            return;
        };
        for (i, size, img) in self.pending_thumbnails.drain(..) {
            self.loading.remove(&(i, size));
            if let Some(img) = img {
                let quality = self.textures.get(&i).map(|t| t.2).unwrap_or(0);
                if size > quality {
                    if let Ok(t) = r.texture(&img) {
                        let bytes = img.width() as usize * img.height() as usize * 4;
                        if let Some(old) = self.textures.insert(
                            i,
                            (t, img.width() as f32 / img.height() as f32, size, bytes),
                        ) {
                            r.delete_texture(old.0);
                        }
                    }
                }
            } else if size > 384 && self.textures.contains_key(&i) {
                // A failed full-size upgrade must not discard a valid preview.
                self.high_failed.insert(i);
                eprintln!(
                    "unable to load high-resolution thumbnail for {}",
                    self.files[i].display()
                );
            } else {
                self.failed.insert(i);
                eprintln!("unable to decode {}", self.files[i].display());
                if let Some(position) = self.filtered.iter().position(|&id| id == i) {
                    self.filtered.remove(position);
                    if self.filtered.is_empty() {
                        self.selected = 0;
                        self.offset = 0.;
                        self.animation_started = None;
                    } else if position < self.selected {
                        self.selected -= 1;
                        self.offset -= 1.;
                        self.animation_from -= 1.;
                    } else if position == self.selected {
                        self.selected = self.selected.min(self.filtered.len() - 1);
                        self.offset = self.selected as f32;
                        self.animation_started = None;
                    }
                }
            }
        }
        let target = self.selected as f32;
        let mut animating = false;
        if let Some(started) = self.animation_started {
            let duration = self.animation_duration_ms as f32 / 1000.;
            let t = if duration == 0. {
                1.
            } else {
                (started.elapsed().as_secs_f32() / duration).min(1.)
            };
            let ease = 1. - (1. - t).powi(3);
            self.offset = self.animation_from + (target - self.animation_from) * ease;
            if t >= 1. {
                self.offset = target;
                self.animation_started = None;
            } else {
                animating = true;
            }
        }
        let mut intro_active = false;
        let intro_progress = if let Some((started, from)) = self.closing {
            let t = (started.elapsed().as_secs_f32() / 0.52).min(1.);
            if t >= 1. {
                self.exit = true;
            } else {
                intro_active = true;
            }
            from * (1. - t.powi(3))
        } else if let Some(started) = self.intro_started {
            let t = (started.elapsed().as_secs_f32() / 0.52).min(1.);
            if t >= 1. {
                self.intro_started = None;
            } else {
                intro_active = true;
            }
            1. - (1. - t).powi(3)
        } else {
            1.
        };
        r.begin();
        if intro_active || self.closing.is_some() {
            let half = (self.width as f32 * 0.5 + self.height as f32 * 0.09) * intro_progress;
            r.reveal_cards(Some(half));
        }
        let h = (self.height as f32 * 0.4).min(480.).max(100.);
        let y = (self.height as f32 - h) * 0.5;
        let idle_w = (h * 0.42 * self.cfg.card_width as f32 / 180.).round();
        let spacing = idle_w + 6.;
        let frac = self.offset - self.offset.floor();
        let aspect_at = |position: isize| -> f32 {
            if self.filtered.is_empty() {
                return 16. / 9.;
            }
            let n = position.rem_euclid(self.filtered.len() as isize) as usize;
            self.textures
                .get(&self.filtered[n])
                .map(|t| t.1)
                .unwrap_or(16. / 9.)
        };
        let growth_a = (1. - frac)
            * ((h * aspect_at(self.offset.floor() as isize))
                .min(self.width as f32 * 0.64)
                .max(idle_w)
                - idle_w);
        let growth_b = frac
            * ((h * aspect_at(self.offset.floor() as isize + 1))
                .min(self.width as f32 * 0.64)
                .max(idle_w)
                - idle_w);
        let half_growth = (growth_a + growth_b) * 0.5;
        let mut visible = HashSet::new();
        let count = self.filtered.len() as isize;
        let center = self.offset.round() as isize;
        let radius = (self.width as f32 / spacing / 2.).ceil() as isize + 3;
        for step in 0..=(radius * 2) {
            if count == 0 {
                break;
            }
            let displacement = if step == 0 {
                0
            } else if step % 2 == 1 {
                (step + 1) / 2
            } else {
                -step / 2
            };
            let position = center + displacement;
            let n = position.rem_euclid(count) as usize;
            if !visible.insert(n) {
                continue;
            }
            let d = position as f32 - self.offset;
            let near = (1. - d.abs()).max(0.);
            let aspect = self
                .textures
                .get(&self.filtered[n])
                .map(|t| t.1)
                .unwrap_or(16. / 9.);
            let expanded_w = (h * aspect).min(self.width as f32 * 0.64).max(idle_w);
            let w = idle_w + near * (expanded_w - idle_w);
            let card_h = h * (0.92 + 0.08 * near);
            let card_y = y + (h - card_h) * 0.5;
            let push = if d <= -1. {
                -frac * half_growth - growth_a / 2.
            } else if d <= 0. {
                -frac * half_growth
            } else if d < 1. {
                (1. - frac) * half_growth
            } else {
                (1. - frac) * half_growth + growth_b / 2.
            };
            let shear = card_h * 0.18;
            let x = self.width as f32 / 2. + d * spacing + push - w / 2. - shear / 2.;
            if x + w + shear + 8. < 0. || x - 8. > self.width as f32 {
                continue;
            }
            let i = self.filtered[n];
            if n == self.selected {
                r.rect(
                    x - 2.,
                    card_y - 2.,
                    w + 4.,
                    card_h + 4.,
                    shear,
                    [1., 1., 1., 1.],
                    None,
                );
            }
            if let Some((texture, aspect, _, _)) = self.textures.get(&i) {
                r.image_rect(x, card_y, w, card_h, shear, *texture, *aspect);
            } else {
                r.rect(x, card_y, w, card_h, shear, [0.09, 0.09, 0.09, 1.], None);
            }
        }
        if intro_active {
            r.reveal_cards(None);
        }
        if !self.filtered.is_empty() {
            // Low-resolution images are prefetched in the direction of travel;
            // upgrade only the settled selection to full resolution.
            let count = self.filtered.len() as isize;
            let low_size = 384u32;
            let full_size = ((h * self.scale as f32 * 1.25).ceil() as u32).clamp(768, 1536);
            let mut candidates = Vec::new();
            for distance in 0..=16isize {
                if distance == 0 {
                    candidates.push((self.selected as isize, low_size));
                } else {
                    candidates.push((
                        self.selected as isize + distance * self.direction as isize,
                        low_size,
                    ));
                    if distance <= 6 {
                        candidates.push((
                            self.selected as isize - distance * self.direction as isize,
                            low_size,
                        ));
                    }
                }
                if distance == 2 && !animating {
                    candidates.push((self.selected as isize, full_size));
                }
            }
            for (position, size) in candidates {
                if self.loading.len() >= 2 {
                    break;
                }
                let index = self.filtered[position.rem_euclid(count) as usize];
                if self.failed.contains(&index)
                    || (size > low_size && self.high_failed.contains(&index))
                    || self.textures.get(&index).is_some_and(|t| t.2 >= size)
                    || self.loading.iter().any(|(i, _)| *i == index)
                {
                    continue;
                }
                self.loading.insert((index, size));
                let path = self.files[index].clone();
                let tx = self.sender.clone();
                std::thread::spawn(move || {
                    let image =
                        std::panic::catch_unwind(|| load_thumbnail(&path, size)).unwrap_or(None);
                    let _ = tx.send((index, size, image));
                });
            }
            // Keep GPU memory bounded while retaining the closest prefetched images.
            let mut bytes: usize = self.textures.values().map(|t| t.3).sum();
            if self.textures.len() > 32 || bytes > 128 * 1024 * 1024 {
                let mut ordered: Vec<_> = self.textures.keys().copied().collect();
                ordered.sort_by_key(|i| {
                    let pos = self.filtered.iter().position(|v| v == i);
                    match pos {
                        Some(p) => {
                            let d = p.abs_diff(self.selected);
                            d.min(self.filtered.len() - d)
                        }
                        None => usize::MAX,
                    }
                });
                for index in ordered.into_iter().rev() {
                    if self.textures.len() <= 32 && bytes <= 128 * 1024 * 1024 {
                        break;
                    }
                    if let Some(old) = self.textures.remove(&index) {
                        bytes -= old.3;
                        r.delete_texture(old.0);
                    }
                }
            }
        }
        let label = if !self.message.is_empty() {
            format!("Ошибка: {}", self.message.trim())
        } else if self.filtered.is_empty() {
            if self.query.is_empty() {
                "Нет обоев в папке".to_string()
            } else {
                "Нет результатов".to_string()
            }
        } else if self.search {
            format!("wallpaper  /{}|", self.query)
        } else if !self.query.is_empty() {
            format!("wallpaper  /{}", self.query)
        } else {
            "wallpaper".to_string()
        };
        let px = 2u32;
        let bar_h = 40u32;
        let tw = (320u32.max((label.chars().count() as u32 * 10 + 40).min(self.width)))
            .min(self.width)
            .max(1);
        let bar_changed = self
            .bar_cache
            .as_ref()
            .is_none_or(|(old, width, _)| old != &label || *width != tw);
        if bar_changed {
            if let Some((_, _, texture)) = self.bar_cache.take() {
                r.delete_texture(texture);
            }
            let mut pixels = image::RgbaImage::new(tw * px, bar_h * px);
            {
                let mut b = cosmic_text::Buffer::new(
                    &mut self.font,
                    cosmic_text::Metrics::new(15. * px as f32, 20. * px as f32),
                );
                let mut b = b.borrow_with(&mut self.font);
                b.set_size(Some((tw * px) as f32), Some((bar_h * px) as f32));
                b.set_text(
                    &label,
                    &cosmic_text::Attrs::new().family(cosmic_text::Family::Monospace),
                    cosmic_text::Shaping::Advanced,
                );
                b.shape_until_scroll(true);
                let text_w = b.layout_runs().map(|run| run.line_w).fold(0., f32::max);
                let dx = ((tw * px) as f32 - text_w).max(0.) as i32 / 2;
                let dy = 9 * px as i32;
                b.draw(
                    &mut self.swash,
                    cosmic_text::Color::rgb(255, 255, 255),
                    |x, y, w, h, c| {
                        for yy in (y + dy).max(0)..(y + dy + h as i32).min((bar_h * px) as i32) {
                            for xx in (x + dx).max(0)..(x + dx + w as i32).min((tw * px) as i32) {
                                pixels.put_pixel(
                                    xx as u32,
                                    yy as u32,
                                    image::Rgba([c.r(), c.g(), c.b(), c.a()]),
                                );
                            }
                        }
                    },
                );
            }
            if let Ok(texture) = r.texture(&pixels) {
                self.bar_cache = Some((label.clone(), tw, texture));
            }
        }
        let bx = (self.width as f32 - tw as f32) / 2.;
        let by = (y - 24. - bar_h as f32).max(0.);
        r.rect(bx, by, tw as f32, bar_h as f32, 0., [1., 1., 1., 1.], None);
        r.rect(
            bx + 2.,
            by + 2.,
            tw as f32 - 4.,
            bar_h as f32 - 4.,
            0.,
            [0.02, 0.02, 0.02, 0.95],
            None,
        );
        if let Some((_, _, t)) = &self.bar_cache {
            r.rect(
                bx,
                by,
                tw as f32,
                bar_h as f32,
                0.,
                [1., 1., 1., 1.],
                Some(*t),
            );
        }
        let layer = self.layer.as_ref().unwrap();
        if (animating || intro_active) && !self.frame_pending {
            layer.wl_surface().frame(qh, layer.wl_surface().clone());
            self.frame_pending = true;
        }
        if let Err(e) = r.present() {
            self.fatal = Some(format!("render: {e}"));
            self.exit = true;
            return;
        }
    }
}
impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        scale: i32,
    ) {
        self.scale = scale.max(2);
        surface.set_buffer_scale(self.scale);
        if let Some(r) = &mut self.renderer {
            r.resize(self.width, self.height, self.scale);
        }
        self.redraw(qh)
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        time: u32,
    ) {
        if std::env::var_os("WALLTILTED_TRACE").is_some()
            && self.animation_started.is_some()
        {
            eprintln!("frame {time}");
        }
        self.frame_pending = false;
        self.redraw(qh)
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}
impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}
impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.exit = true
    }
    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &LayerSurface,
        c: LayerSurfaceConfigure,
        _: u32,
    ) {
        self.width = c.new_size.0.max(1);
        self.height = c.new_size.1.max(1);
        if let Some(r) = &mut self.renderer {
            r.resize(self.width, self.height, self.scale)
        } else {
            match Renderer::new(
                &self.conn,
                self.layer.as_ref().unwrap().wl_surface(),
                self.width,
                self.height,
                self.scale,
            ) {
                Ok(r) => self.renderer = Some(r),
                Err(e) => {
                    self.fatal = Some(format!("EGL: {e}"));
                    self.exit = true;
                    return;
                }
            }
        }
        if !self.configured {
            self.intro_started = Some(Instant::now());
        }
        self.configured = true;
        self.redraw(qh)
    }
}
impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        c: Capability,
    ) {
        match c {
            Capability::Keyboard if self.keyboard.is_none() => {
                let repeat_qh = qh.clone();
                self.keyboard = self
                    .seat_state
                    .get_keyboard_with_repeat(
                        qh,
                        &seat,
                        None,
                        self.loop_handle.clone(),
                        Box::new(move |app: &mut App, _, event| {
                            app.user_interacted = true;
                            app.repeating = true;
                            app.key(event);
                            app.repeating = false;
                            app.request_redraw(&repeat_qh);
                        }),
                    )
                    .ok()
            }
            Capability::Pointer if self.pointer.is_none() => {
                self.pointer = self.seat_state.get_pointer(qh, &seat).ok()
            }
            _ => {}
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        c: Capability,
    ) {
        match c {
            Capability::Keyboard => {
                if let Some(k) = self.keyboard.take() {
                    k.release()
                }
            }
            Capability::Pointer => {
                if let Some(p) = self.pointer.take() {
                    p.release()
                }
            }
            _ => {}
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}
impl KeyboardHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
    }
    fn press_key(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        e: KeyEvent,
    ) {
        self.user_interacted = true;
        self.key(e);
        self.request_redraw(qh)
    }
    fn repeat_key(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        e: KeyEvent,
    ) {
        self.user_interacted = true;
        self.repeating = true;
        self.key(e);
        self.repeating = false;
        self.request_redraw(qh)
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }
    fn update_repeat_info(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        info: RepeatInfo,
    ) {
        self.scroll_interval_ms = match info {
            RepeatInfo::Repeat { rate, .. } => 1000u32.div_ceil(rate.get()).max(60),
            RepeatInfo::Disable => 60,
        };
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
    }
}
impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for e in events {
            if matches!(e.kind, PointerEventKind::Press { .. }) {
                self.user_interacted = true;
            }
            match e.kind {
                PointerEventKind::Axis {
                    time,
                    horizontal,
                    vertical,
                    source,
                } => {
                    if self
                        .layer
                        .as_ref()
                        .is_none_or(|layer| layer.wl_surface() != &e.surface)
                    {
                        continue;
                    }
                    let wheel = matches!(
                        source,
                        Some(wl_pointer::AxisSource::Wheel | wl_pointer::AxisSource::WheelTilt)
                    );
                    let axis = if wheel && horizontal.is_none() {
                        vertical
                    } else {
                        horizontal
                    };
                    let amount = if axis.value120 != 0 {
                        f64::from(axis.value120) * 24.0 / 120.0
                    } else if axis.discrete != 0 {
                        f64::from(axis.discrete) * 24.0
                    } else {
                        axis.absolute
                    };
                    if let Some(direction) =
                        self.touchpad_scroll
                            .push(time, amount, axis.stop, self.scroll_interval_ms)
                    {
                        self.user_interacted = true;
                        self.repeating = true;
                        self.move_by(direction);
                        self.repeating = false;
                    }
                }
                PointerEventKind::Press { button: 0x110, .. } => {
                    let px = e.position.0 as f32;
                    let py = e.position.1 as f32;
                    let h = (self.height as f32 * 0.4).min(480.).max(100.);
                    let y = (self.height as f32 - h) * 0.5;
                    let idle = (h * 0.42 * self.cfg.card_width as f32 / 180.).round();
                    let spacing = idle + 6.;
                    let count = self.filtered.len() as isize;
                    let frac = self.offset - self.offset.floor();
                    let aspect_at = |position: isize| -> f32 {
                        if count == 0 {
                            return 16. / 9.;
                        }
                        let n = position.rem_euclid(count) as usize;
                        self.textures
                            .get(&self.filtered[n])
                            .map(|t| t.1)
                            .unwrap_or(16. / 9.)
                    };
                    let ga = (1. - frac)
                        * ((h * aspect_at(self.offset.floor() as isize))
                            .min(self.width as f32 * 0.64)
                            .max(idle)
                            - idle);
                    let gb = frac
                        * ((h * aspect_at(self.offset.floor() as isize + 1))
                            .min(self.width as f32 * 0.64)
                            .max(idle)
                            - idle);
                    let half = (ga + gb) / 2.;
                    let mut hit = None;
                    if count > 0 {
                        let center = self.offset.round() as isize;
                        let radius = (self.width as f32 / spacing / 2.).ceil() as isize + 3;
                        for pos in center - radius..=center + radius {
                            let n = pos.rem_euclid(count) as usize;
                            let d = pos as f32 - self.offset;
                            let near = (1. - d.abs()).max(0.);
                            let w = idle
                                + near
                                    * ((h * aspect_at(pos))
                                        .min(self.width as f32 * 0.64)
                                        .max(idle)
                                        - idle);
                            let ch = h * (0.92 + 0.08 * near);
                            let cy = y + (h - ch) / 2.;
                            let shear = ch * 0.18;
                            let push = if d <= -1. {
                                -frac * half - ga / 2.
                            } else if d <= 0. {
                                -frac * half
                            } else if d < 1. {
                                (1. - frac) * half
                            } else {
                                (1. - frac) * half + gb / 2.
                            };
                            let x =
                                self.width as f32 / 2. + d * spacing + push - w / 2. - shear / 2.;
                            let local_x = px - x - shear * (1. - (py - cy) / ch);
                            if py >= cy && py <= cy + ch && local_x >= 0. && local_x <= w {
                                hit = Some((n, d));
                            }
                        }
                    }
                    if let Some((n, d)) = hit {
                        if self.last_click.is_some_and(|(i, t)| {
                            i == n && t.elapsed() < Duration::from_millis(400)
                        }) {
                            self.selected = n;
                            self.apply();
                        } else {
                            let old = self.selected as f32;
                            self.selected = n;
                            self.offset += n as f32 - old - d.round();
                            self.animation_from = self.offset;
                            self.animation_started = Some(Instant::now());
                            self.last_click = Some((n, Instant::now()));
                        }
                    } else if py < y - 24. - 40. || py > y {
                        self.exit = true;
                    }
                }
                _ => {}
            }
        }
        self.request_redraw(qh)
    }
}
delegate_compositor!(App);
delegate_output!(App);
delegate_seat!(App);
delegate_keyboard!(App);
delegate_pointer!(App);
delegate_layer!(App);
delegate_registry!(App);
impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

fn load_thumbnail(path: &std::path::Path, size: u32) -> Option<image::RgbaImage> {
    use std::hash::{Hash, Hasher};
    let meta = std::fs::metadata(path).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    2u8.hash(&mut hasher);
    size.hash(&mut hasher);
    path.hash(&mut hasher);
    meta.len().hash(&mut hasher);
    meta.modified().ok()?.hash(&mut hasher);
    let root = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")));
    let cache = root.map(|p| {
        p.join("walltilted")
            .join(format!("{:016x}.png", hasher.finish()))
    });
    if let Some(p) = &cache {
        if let Ok(im) = image::open(p) {
            return Some(im.to_rgba8());
        }
    }
    let mut reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let scaled_jpeg = if size <= 384 && reader.format() == Some(image::ImageFormat::Jpeg) {
        load_scaled_jpeg(path, size)
    } else {
        None
    };
    let im = match scaled_jpeg {
        Some(image) => image,
        None => resize_thumbnail(reader.decode().ok()?, size),
    };
    if let Some(p) = cache {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = im.save(p);
    }
    Some(im)
}

fn resize_thumbnail(image: image::DynamicImage, size: u32) -> image::RgbaImage {
    if image.width() <= size.saturating_mul(2) && image.height() <= size {
        image.to_rgba8()
    } else {
        image.thumbnail(size.saturating_mul(2), size).to_rgba8()
    }
}

/// JPEG supports reduced-size IDCT, avoiding a full-resolution allocation for strip thumbnails.
fn load_scaled_jpeg(path: &std::path::Path, size: u32) -> Option<image::RgbaImage> {
    let file = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut decoder = jpeg_decoder::Decoder::new(file);
    decoder.set_max_decoding_buffer_size(128 * 1024 * 1024);
    decoder
        .scale(
            size.saturating_mul(2).min(u16::MAX as u32) as u16,
            size.min(u16::MAX as u32) as u16,
        )
        .ok()?;
    let bytes = decoder.decode().ok()?;
    let info = decoder.info()?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    let image = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            image::DynamicImage::ImageRgb8(image::RgbImage::from_raw(w, h, bytes)?)
        }
        jpeg_decoder::PixelFormat::L8 => {
            image::DynamicImage::ImageLuma8(image::GrayImage::from_raw(w, h, bytes)?)
        }
        _ => return None,
    };
    Some(resize_thumbnail(image, size))
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(renderer) = self.renderer.take() {
            if let Some((_, _, texture)) = self.bar_cache.take() {
                renderer.delete_texture(texture);
            }
            for (_, texture) in self.textures.drain() {
                renderer.delete_texture(texture.0);
            }
            drop(renderer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_thumbnail_is_refreshed_when_image_changes() {
        let root =
            std::env::temp_dir().join(format!("wallpaper-cache-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("image.png");
        let previous = std::env::var_os("XDG_CACHE_HOME");
        std::env::set_var("XDG_CACHE_HOME", &root);
        image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]))
            .save(&path)
            .unwrap();
        assert_eq!(
            load_thumbnail(&path, 768).unwrap().get_pixel(0, 0).0,
            [255, 0, 0, 255]
        );
        image::RgbaImage::from_pixel(3, 2, image::Rgba([0, 255, 0, 255]))
            .save(&path)
            .unwrap();
        assert_eq!(
            load_thumbnail(&path, 768).unwrap().get_pixel(0, 0).0,
            [0, 255, 0, 255]
        );
        // JPEG content under a PNG extension must be detected from its header.
        let mislabeled = root.join("jpeg-as-png.png");
        image::RgbImage::from_pixel(32, 24, image::Rgb([80, 120, 160]))
            .save_with_format(&mislabeled, image::ImageFormat::Jpeg)
            .unwrap();
        assert_eq!(
            load_thumbnail(&mislabeled, 384).unwrap().dimensions(),
            (32, 24)
        );
        assert_eq!(
            load_thumbnail(&mislabeled, 768).unwrap().dimensions(),
            (32, 24)
        );
        if let Some(value) = previous {
            std::env::set_var("XDG_CACHE_HOME", value);
        } else {
            std::env::remove_var("XDG_CACHE_HOME");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
