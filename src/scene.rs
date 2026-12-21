//! Native artwork surfaces and interaction-driven depth. No audio or library state.
use adw::prelude::*;
use gtk::{gdk, glib, graphene, gsk, subclass::prelude::*};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

thread_local! {
    static BACKDROPS: RefCell<HashMap<usize, gdk::Texture>> = RefCell::new(HashMap::new());
}

/// Associate a pre-blurred tiny backdrop texture with its source cover texture.
pub fn register_backdrop(texture: &gdk::Texture, blurred: gdk::Texture) {
    let key = texture.as_ptr() as usize;
    BACKDROPS.with(|b| {
        b.borrow_mut().insert(key, blurred);
    });
}

/// Release the pre-blurred backdrop associated with an evicted cover texture.
pub fn unregister_backdrop(texture: &gdk::Texture) {
    let key = texture.as_ptr() as usize;
    BACKDROPS.with(|b| {
        b.borrow_mut().remove(&key);
    });
}

fn lookup_backdrop(paintable: &gdk::Paintable) -> Option<gdk::Texture> {
    let key = paintable.as_ptr() as usize;
    BACKDROPS.with(|b| b.borrow().get(&key).cloned())
}

/// Monitor refresh interval in microseconds, defaulting to 144 Hz until timings populate.
pub fn clock_refresh_us(clock: &gdk::FrameClock) -> i64 {
    clock
        .current_timings()
        .map(|t| t.refresh_interval())
        .filter(|&r| r > 0)
        .unwrap_or(6_944)
}

/// Walk up to four ancestors to locate the enclosing `Sleeve`, if any.
pub fn parent_sleeve(widget: &gtk::Widget) -> Option<Sleeve> {
    let mut parent = widget.parent();
    for _ in 0..4 {
        let p = parent?;
        if let Some(s) = p.downcast_ref::<Sleeve>() {
            return Some(s.clone());
        }
        parent = p.parent();
    }
    None
}

fn rect(w: f32, h: f32) -> graphene::Rect {
    graphene::Rect::new(0., 0., w, h)
}
fn color(r: f32, g: f32, b: f32, a: f32) -> gdk::RGBA {
    gdk::RGBA::new(r, g, b, a)
}
fn artwork_bounds(widget: &gtk::Widget, width: f32, height: f32) -> graphene::Rect {
    if let Some(p) = widget.downcast_ref::<gtk::Picture>() {
        let ratio = p
            .paintable()
            .map_or(1., |p| p.intrinsic_aspect_ratio() as f32)
            .max(0.01);
        let w = width.min(height * ratio);
        let h = w / ratio;
        return graphene::Rect::new((width - w) / 2., (height - h) / 2., w, h);
    }
    if let Some(child) = widget.first_child() {
        return artwork_bounds(&child, width, height);
    }
    rect(width, height)
}

fn inner_picture(widget: &gtk::Widget) -> Option<gtk::Picture> {
    if let Some(p) = widget.downcast_ref::<gtk::Picture>() {
        return Some(p.clone());
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        if let Some(p) = inner_picture(&c) {
            return Some(p);
        }
        child = c.next_sibling();
    }
    None
}

mod stage {
    use super::*;
    #[derive(Default)]
    pub struct Stage {
        pub child: RefCell<Option<gtk::Widget>>,
        pub image: RefCell<Option<gdk::Paintable>>,
        pub background: RefCell<Option<gsk::RenderNode>>,
        pub dimensions: Cell<(i32, i32)>,
        pub has_image: Cell<bool>,
    }
    #[glib::object_subclass]
    impl ObjectSubclass for Stage {
        const NAME: &'static str = "FlackerArtworkStage";
        type Type = super::Stage;
        type ParentType = gtk::Widget;
    }
    impl ObjectImpl for Stage {
        fn dispose(&self) {
            if let Some(child) = self.child.take() {
                child.unparent();
            }
            self.image.take();
            self.background.take();
        }
    }
    impl WidgetImpl for Stage {
        fn measure(&self, o: gtk::Orientation, s: i32) -> (i32, i32, i32, i32) {
            let (minimum, natural, minimum_baseline, natural_baseline) = self
                .child
                .borrow()
                .as_ref()
                .map_or((0, 0, -1, -1), |c| c.measure(o, s));
            // The page switches composition at its breakpoint. Do not let the
            // previous wide composition prevent the window reaching that width.
            (
                minimum.min(if o == gtk::Orientation::Horizontal {
                    300
                } else {
                    160
                }),
                natural,
                minimum_baseline,
                natural_baseline,
            )
        }
        fn size_allocate(&self, w: i32, h: i32, b: i32) {
            if self.dimensions.replace((w, h)) != (w, h) {
                self.background.take();
            }
            if let Some(c) = self.child.borrow().as_ref() {
                c.allocate(w, h, b, None);
            }
        }
        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let w = obj.width() as f32;
            let h = obj.height() as f32;
            if w <= 0. || h <= 0. {
                return;
            }
            let bounds = rect(w, h);
            s.push_rounded_clip(&gsk::RoundedRect::from_rect(bounds, 24.));
            if self.background.borrow().is_none() {
                let bg = gtk::Snapshot::new();
                bg.append_color(&color(0.055, 0.068, 0.07, 1.), &bounds);
                let has_image = self.image.borrow().is_some();
                self.has_image.set(has_image);
                if let Some(image) = self.image.borrow().as_ref() {
                    let ratio = (image.intrinsic_aspect_ratio() as f32).max(0.1);
                    let iw = (w * 1.12).max(h * ratio * 1.12);
                    let ih = iw / ratio;
                    if let Some(blurred) = super::lookup_backdrop(image) {
                        bg.append_texture(
                            &blurred,
                            &graphene::Rect::new((w - iw) * 0.5, (h - ih) * 0.45, iw, ih),
                        );
                    } else {
                        // Fallback blur at 1/4 resolution for paintables not registered via ArtCache.
                        const DOWN: f32 = 4.0;
                        bg.save();
                        bg.push_clip(&bounds);
                        bg.scale(DOWN, DOWN);
                        bg.push_blur((28. / DOWN) as f64);
                        bg.translate(&graphene::Point::new(
                            (w - iw) * 0.5 / DOWN,
                            (h - ih) * 0.45 / DOWN,
                        ));
                        image.snapshot(&bg, (iw / DOWN) as f64, (ih / DOWN) as f64);
                        bg.pop();
                        bg.pop();
                        bg.restore();
                    }
                    bg.append_linear_gradient(
                        &bounds,
                        &graphene::Point::new(0., 0.),
                        &graphene::Point::new(w, h * 0.35),
                        &[
                            gsk::ColorStop::new(0., color(0.02, 0.03, 0.035, 0.91)),
                            gsk::ColorStop::new(0.55, color(0.02, 0.03, 0.035, 0.64)),
                            gsk::ColorStop::new(1., color(0.02, 0.03, 0.035, 0.23)),
                        ],
                    );
                    bg.append_linear_gradient(
                        &bounds,
                        &graphene::Point::new(0., h * 0.3),
                        &graphene::Point::new(0., h),
                        &[
                            gsk::ColorStop::new(0., color(0.02, 0.025, 0.03, 0.)),
                            gsk::ColorStop::new(1., color(0.02, 0.025, 0.03, 0.55)),
                        ],
                    );
                }
                self.background.replace(bg.to_node());
            }
            if let Some(bg) = self.background.borrow().as_ref() {
                s.append_node(bg);
            }
            if let Some(c) = self.child.borrow().as_ref() {
                obj.snapshot_child(c, s);
            }
            s.pop();
        }
    }
}
glib::wrapper! {
    pub struct Stage(ObjectSubclass<stage::Stage>) @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}
impl Stage {
    pub fn new(child: &impl IsA<gtk::Widget>, picture: &gtk::Picture) -> Self {
        let w: Self = glib::Object::new();
        w.add_css_class("artwork-stage");
        child.add_css_class("scene-content");
        child.set_parent(&w);
        w.imp().child.replace(Some(child.as_ref().clone()));
        w.imp().image.replace(picture.paintable());
        let weak = w.downgrade();
        picture.connect_paintable_notify(move |p| {
            if let Some(w) = weak.upgrade() {
                let paintable = p.paintable();
                let empty = paintable.is_none();
                w.imp().image.replace(paintable);
                if p.opacity() > 0.001 || !w.imp().has_image.get() || empty {
                    w.imp().background.take();
                    w.queue_draw();
                }
            }
        });
        w
    }
}

mod sleeve {
    use super::*;
    #[derive(Default)]
    pub struct Sleeve {
        pub child: RefCell<Option<gtk::Widget>>,
        pub pose: Cell<(f32, f32, f32)>,
        pub target: Cell<(f32, f32, f32)>,
        pub ticking: Cell<bool>,
        pub generation: Cell<u64>,
        pub rest: Cell<f32>,
    }
    #[glib::object_subclass]
    impl ObjectSubclass for Sleeve {
        const NAME: &'static str = "FlackerSleeve";
        type Type = super::Sleeve;
        type ParentType = gtk::Widget;
    }
    impl ObjectImpl for Sleeve {
        fn dispose(&self) {
            self.generation.set(self.generation.get().wrapping_add(1));
            self.ticking.set(false);
            if let Some(c) = self.child.take() {
                c.unparent();
            }
        }
    }
    impl WidgetImpl for Sleeve {
        fn measure(&self, o: gtk::Orientation, s: i32) -> (i32, i32, i32, i32) {
            self.child
                .borrow()
                .as_ref()
                .map_or((0, 0, -1, -1), |c| c.measure(o, s))
        }
        fn size_allocate(&self, w: i32, h: i32, b: i32) {
            if let Some(c) = self.child.borrow().as_ref() {
                c.allocate(w, h, b, None);
            }
        }
        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let w = obj.width() as f32;
            let h = obj.height() as f32;
            if w <= 0. || h <= 0. {
                return;
            }
            let pic = self.child.borrow().as_ref().and_then(inner_picture);
            let show_frame = pic
                .as_ref()
                .is_none_or(|p| p.opacity() > 0.001 && p.paintable().is_some());
            let (x, y, lift) = self.pose.get();
            s.save();
            s.translate(&graphene::Point::new(w / 2., h / 2. - lift * 12.));
            let software = obj
                .native()
                .and_then(|n| n.renderer())
                .is_some_and(|r| r.is::<gsk::CairoRenderer>());
            if software {
                // Cairo cannot render projective nodes. Keep the interaction
                // legible using an affine lift/tilt instead of a pink fallback.
                s.rotate(x * 2. - y);
            } else if lift > 0.001 {
                s.perspective(900.);
                s.rotate_3d(-y * 10., &graphene::Vec3::new(1., 0., 0.));
                s.rotate_3d(x * 12., &graphene::Vec3::new(0., 1., 0.));
            }
            s.rotate(self.rest.get());
            s.scale(1. + lift * 0.035, 1. + lift * 0.035);
            s.translate(&graphene::Point::new(-w / 2., -h / 2.));
            let bounds = self
                .child
                .borrow()
                .as_ref()
                .map_or(rect(w, h), |c| artwork_bounds(c, w, h));
            if show_frame {
                s.append_outset_shadow(
                    &gsk::RoundedRect::from_rect(bounds, 2.),
                    &color(0., 0., 0., 0.23 + lift * 0.17),
                    0.,
                    7. + lift * 9.,
                    0.,
                    22.,
                );
            }
            // Always snapshot the child so GTK keeps it in the invalidation chain
            // when the picture opacity transitions back from 0 to 1.
            if let Some(c) = self.child.borrow().as_ref() {
                obj.snapshot_child(c, s);
            }
            if show_frame {
                // Subtle hairline edge so pure-white and pure-black sleeves stay framed on either theme.
                s.append_border(
                    &gsk::RoundedRect::from_rect(bounds, 2.),
                    &[1., 1., 1., 1.],
                    &[color(0.5, 0.56, 0.58, 0.22); 4],
                );
                if lift > 0.001 {
                    s.push_clip(&bounds);
                    let center = (0.5 + x * 0.18) * w;
                    s.append_linear_gradient(
                        &bounds,
                        &graphene::Point::new(center - w * 0.6, 0.),
                        &graphene::Point::new(center + w * 0.6, h),
                        &[
                            gsk::ColorStop::new(0., color(1., 1., 1., 0.)),
                            gsk::ColorStop::new(0.48, color(1., 1., 1., lift * 0.18)),
                            gsk::ColorStop::new(0.58, color(1., 1., 1., lift * 0.02)),
                            gsk::ColorStop::new(1., color(1., 1., 1., 0.)),
                        ],
                    );
                    s.pop();
                }
            }
            s.restore();
        }
    }
}
glib::wrapper! {
    pub struct Sleeve(ObjectSubclass<sleeve::Sleeve>) @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}
impl Sleeve {
    pub fn new(child: &impl IsA<gtk::Widget>, rest: f32) -> Self {
        let w: Self = glib::Object::new();
        child.set_parent(&w);
        w.imp().child.replace(Some(child.as_ref().clone()));
        w.imp().rest.set(rest);
        w.set_overflow(gtk::Overflow::Visible);
        let motion = gtk::EventControllerMotion::new();
        let weak = w.downgrade();
        motion.connect_motion(move |_, x, y| {
            if let Some(w) = weak.upgrade() {
                w.pose(
                    ((x as f32 / w.width().max(1) as f32) * 2. - 1.).clamp(-1., 1.),
                    ((y as f32 / w.height().max(1) as f32) * 2. - 1.).clamp(-1., 1.),
                    1.,
                );
            }
        });
        let weak = w.downgrade();
        motion.connect_leave(move |_| {
            if let Some(w) = weak.upgrade() {
                w.pose(0., 0., 0.);
            }
        });
        w.add_controller(motion);
        w.connect_unmap(|w| w.reset());
        w
    }
    pub fn child(&self) -> gtk::Widget {
        self.imp().child.borrow().as_ref().unwrap().clone()
    }
    pub fn visual_pose(&self) -> (f32, f32, f32, f32) {
        let (x, y, lift) = self.imp().pose.get();
        (x, y, lift, self.imp().rest.get())
    }
    pub fn rest_angle(&self) -> f32 {
        self.imp().rest.get()
    }
    pub fn reset(&self) {
        self.imp()
            .generation
            .set(self.imp().generation.get().wrapping_add(1));
        self.imp().ticking.set(false);
        self.imp().pose.set((0., 0., 0.));
        self.imp().target.set((0., 0., 0.));
        self.queue_draw();
    }
    pub fn pose(&self, x: f32, y: f32, lift: f32) {
        if !self.is_mapped()
            || !gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations())
        {
            self.reset();
            return;
        }
        let (cx, cy, cl) = self.imp().pose.get();
        if !self.imp().ticking.get()
            && (x - cx).abs() < 0.0015
            && (y - cy).abs() < 0.0015
            && (lift - cl).abs() < 0.0015
        {
            self.imp().pose.set((x, y, lift));
            self.imp().target.set((x, y, lift));
            return;
        }
        self.imp().target.set((x, y, lift));
        if self.imp().ticking.replace(true) {
            return;
        }
        let generation = self.imp().generation.get();
        let prev_us = Cell::new(None::<i64>);
        self.add_tick_callback(move |w, clock| {
            if w.imp().generation.get() != generation || !w.is_mapped() {
                w.imp().ticking.set(false);
                return glib::ControlFlow::Break;
            }
            let now = clock.frame_time();
            let dt = match prev_us.replace(Some(now)) {
                Some(prev) => ((now - prev) as f32 * 1e-6).clamp(0.0005, 0.034),
                None => (clock_refresh_us(clock) as f32 * 1e-6).clamp(0.002, 0.020),
            };
            let (tx, ty, tl) = w.imp().target.get();
            let (cx, cy, cl) = w.imp().pose.get();
            let rate = if tl == 0. { 12. } else { 22. };
            let k = 1. - (-dt * rate).exp();
            let nx = cx + (tx - cx) * k;
            let ny = cy + (ty - cy) * k;
            let nl = cl + (tl - cl) * k;
            if (tx - nx).abs() < 0.0015 && (ty - ny).abs() < 0.0015 && (tl - nl).abs() < 0.0015 {
                w.imp().pose.set((tx, ty, tl));
                w.imp().ticking.set(false);
                w.queue_draw();
                return glib::ControlFlow::Break;
            }
            w.imp().pose.set((nx, ny, nl));
            w.queue_draw();
            glib::ControlFlow::Continue
        });
    }
}

/// One VSync-paced reveal per navigation, with no idle animation and no retained source page.
pub fn reveal(widget: &impl IsA<gtk::Widget>) {
    if !gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations()) {
        return;
    }
    widget.set_opacity(0.22);
    let elapsed_us = Cell::new(0i64);
    let last_us = Cell::new(None::<i64>);
    const DURATION_US: i64 = 180_000;
    widget.add_tick_callback(move |w, clock| {
        if !gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations()) {
            w.set_opacity(1.);
            return glib::ControlFlow::Break;
        }
        let now = clock.frame_time();
        let max_dt = (clock_refresh_us(clock) * 2).clamp(8_500, 34_000);
        let dt = match last_us.replace(Some(now)) {
            Some(prev) => (now - prev).clamp(0, max_dt),
            None => clock_refresh_us(clock).clamp(3_333, 12_000),
        };
        let elapsed = elapsed_us.get().saturating_add(dt);
        elapsed_us.set(elapsed);
        if elapsed >= DURATION_US {
            w.set_opacity(1.);
            return glib::ControlFlow::Break;
        }
        let u = (elapsed as f64 / DURATION_US as f64).clamp(0., 1.);
        let ease = 1. - (1. - u).powi(3);
        w.set_opacity(0.22 + 0.78 * ease);
        glib::ControlFlow::Continue
    });
}
