//! A short-lived artwork overlay. It never retains a recycled album cell.
use adw::prelude::*;
use gtk::{gdk, glib, graphene, subclass::prelude::*};
use std::cell::{Cell, RefCell};

#[derive(Clone)]
pub struct Anchor {
    pub key: String,
    pub bounds: graphene::Rect,
    pub image: gdk::Paintable,
    /// Visual pose captured from the enclosing `Sleeve`: `(x, y, lift, rest_deg)`.
    pub pose: (f32, f32, f32, f32),
}

pub struct Frame {
    pub image: gdk::Paintable,
    pub bounds: graphene::Rect,
    pub pose: (f32, f32, f32, f32),
}

/// C2-smooth monotonic flight curve tuned for 144–300 Hz: avoids EaseOutCubic's sharp
/// initial jump while still feeling immediate and settling softly into place.
fn smooth_flight(u: f32) -> f32 {
    let u = u.clamp(0., 1.);
    let inv = 1. - u;
    1. - inv * inv * inv * (1. + 2.2 * u)
}

mod imp {
    use super::*;
    #[derive(Default)]
    pub struct CoverMotion {
        pub frame: RefCell<Option<Frame>>,
    }
    #[glib::object_subclass]
    impl ObjectSubclass for CoverMotion {
        const NAME: &'static str = "FlackerCoverMotion";
        type Type = super::CoverMotion;
        type ParentType = gtk::Widget;
    }
    impl ObjectImpl for CoverMotion {}
    impl WidgetImpl for CoverMotion {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(f) = self.frame.borrow().as_ref() {
                let rect = super::contain(&f.image, &f.bounds);
                let (x, y, lift, rest) = f.pose;
                let software = self
                    .obj()
                    .native()
                    .and_then(|n| n.renderer())
                    .is_some_and(|r| r.is::<gtk::gsk::CairoRenderer>());
                snapshot.save();
                snapshot.translate(&graphene::Point::new(
                    rect.x() + rect.width() * 0.5,
                    rect.y() + rect.height() * 0.5,
                ));
                if software {
                    snapshot.rotate((x * 2. - y) * lift);
                } else if lift > 0.001 {
                    snapshot.perspective(900.);
                    snapshot.rotate_3d(-y * lift * 10., &graphene::Vec3::new(1., 0., 0.));
                    snapshot.rotate_3d(x * lift * 12., &graphene::Vec3::new(0., 1., 0.));
                }
                if rest.abs() > 0.001 {
                    snapshot.rotate(rest);
                }
                snapshot.translate(&graphene::Point::new(
                    -rect.width() * 0.5,
                    -rect.height() * 0.5,
                ));
                // Render the outset shadow in canonical 320px coordinates so GSK reuses
                // its 9-slice shadow blur cache on every frame of the flight.
                let max_edge = rect.width().max(rect.height()).max(1.);
                let uw = (rect.width() / max_edge * 320.).max(1.);
                let uh = (rect.height() / max_edge * 320.).max(1.);
                snapshot.save();
                snapshot.scale(rect.width() / uw, rect.height() / uh);
                snapshot.append_outset_shadow(
                    &gtk::gsk::RoundedRect::from_rect(graphene::Rect::new(0., 0., uw, uh), 2.),
                    &gdk::RGBA::new(0., 0., 0., 0.23 + lift * 0.17),
                    0.,
                    7. + lift * 9.,
                    0.,
                    22.,
                );
                snapshot.restore();
                f.image
                    .snapshot(snapshot, rect.width() as f64, rect.height() as f64);
                snapshot.append_border(
                    &gtk::gsk::RoundedRect::from_rect(
                        graphene::Rect::new(0., 0., rect.width(), rect.height()),
                        2.,
                    ),
                    &[1., 1., 1., 1.],
                    &[gdk::RGBA::new(0.5, 0.56, 0.58, 0.22); 4],
                );
                snapshot.restore();
            }
        }
    }
}
glib::wrapper! {
    pub struct CoverMotion(ObjectSubclass<imp::CoverMotion>)
        @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}
impl Default for CoverMotion {
    fn default() -> Self {
        let w: Self = glib::Object::new();
        w.set_can_target(false);
        w.set_focusable(false);
        w.set_hexpand(true);
        w.set_vexpand(true);
        w
    }
}
fn contain(image: &gdk::Paintable, b: &graphene::Rect) -> graphene::Rect {
    let ratio = image.intrinsic_aspect_ratio() as f32;
    if ratio <= 0. || b.height() <= 0. {
        return *b;
    }
    let w = b.width().min(b.height() * ratio);
    let h = w / ratio;
    graphene::Rect::new(
        b.x() + (b.width() - w) / 2.,
        b.y() + (b.height() - h) / 2.,
        w,
        h,
    )
}

pub fn find_cover(widget: &gtk::Widget, key: &str) -> Option<gtk::Picture> {
    if widget.widget_name() == format!("cover:{key}") {
        if let Some(p) = widget.downcast_ref::<gtk::Picture>() {
            return Some(p.clone());
        }
    }
    let mut child = widget.first_child();
    while let Some(w) = child {
        if let Some(p) = find_cover(&w, key) {
            return Some(p);
        }
        child = w.next_sibling();
    }
    None
}

mod row {
    use super::*;
    #[derive(Default)]
    pub struct SlideRow {
        pub child: RefCell<Option<gtk::Box>>,
        pub offset: Cell<f32>,
        pub generation: Cell<u64>,
    }
    #[glib::object_subclass]
    impl ObjectSubclass for SlideRow {
        const NAME: &'static str = "FlackerSlideRow";
        type Type = super::SlideRow;
        type ParentType = gtk::Widget;
    }
    impl ObjectImpl for SlideRow {
        fn dispose(&self) {
            self.generation.set(self.generation.get().wrapping_add(1));
            if let Some(child) = self.child.take() {
                child.unparent();
            }
        }
    }
    impl WidgetImpl for SlideRow {
        fn measure(&self, direction: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            self.child
                .borrow()
                .as_ref()
                .map_or((0, 0, -1, -1), |c| c.measure(direction, for_size))
        }
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            if let Some(child) = self.child.borrow().as_ref() {
                child.allocate(width, height, baseline, None);
            }
        }
        fn snapshot(&self, s: &gtk::Snapshot) {
            if let Some(child) = self.child.borrow().as_ref() {
                s.save();
                s.translate(&graphene::Point::new(0., self.offset.get()));
                self.obj().snapshot_child(child, s);
                s.restore();
            }
        }
    }
}
glib::wrapper! {
    pub struct SlideRow(ObjectSubclass<row::SlideRow>)
        @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}
impl SlideRow {
    pub fn new(child: &gtk::Box) -> Self {
        let w: Self = glib::Object::new();
        child.set_parent(&w);
        w.imp().child.replace(Some(child.clone()));
        w
    }
    pub fn child(&self) -> gtk::Box {
        self.imp().child.borrow().as_ref().unwrap().clone()
    }
    pub fn reset(&self) {
        self.imp()
            .generation
            .set(self.imp().generation.get().wrapping_add(1));
        self.imp().offset.set(0.);
        self.queue_draw();
    }
    pub fn shift(&self, rows: i32) {
        self.reset();
        if rows == 0 || !gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations()) {
            return;
        }
        let generation = self.imp().generation.get();
        let elapsed_us = Cell::new(0i64);
        let last_us = Cell::new(None::<i64>);
        const DURATION_US: i64 = 170_000;
        self.add_tick_callback(move |w, clock| {
            if !w.is_mapped() || w.imp().generation.get() != generation {
                return glib::ControlFlow::Break;
            }
            let now = clock.frame_time();
            let max_dt = (crate::scene::clock_refresh_us(clock) * 2).clamp(8_500, 34_000);
            let dt = match last_us.replace(Some(now)) {
                Some(prev) => (now - prev).clamp(0, max_dt),
                None => crate::scene::clock_refresh_us(clock).clamp(3_333, 12_000),
            };
            let elapsed = elapsed_us.get().saturating_add(dt);
            elapsed_us.set(elapsed);
            if elapsed >= DURATION_US {
                w.reset();
                return glib::ControlFlow::Break;
            }
            let u = (elapsed as f32 / DURATION_US as f32).clamp(0., 1.);
            let ease = 1. - (1. - u).powi(3);
            let distance = rows.clamp(-2, 2) as f32 * w.height() as f32;
            w.imp().offset.set(distance * (1. - ease));
            w.queue_draw();
            glib::ControlFlow::Continue
        });
    }
}

fn set_cover_opacity(picture: &gtk::Picture, opacity: f64) {
    picture.set_opacity(opacity);
    picture.queue_draw();
    let mut parent = picture.parent();
    for _ in 0..3 {
        let Some(p) = parent else { break };
        p.queue_draw();
        if p.is::<crate::scene::Sleeve>() {
            break;
        }
        parent = p.parent();
    }
}

#[derive(Default)]
pub struct Motion {
    pub layer: CoverMotion,
    pub pending: RefCell<Option<Anchor>>,
    pub requested: RefCell<Option<Anchor>>,
    generation: Cell<u64>,
    flying: Cell<bool>,
    hidden: RefCell<Vec<glib::WeakRef<gtk::Picture>>>,
    claimed: Cell<bool>,
    pub from_feature: Cell<bool>,
    pub started: Cell<u32>,
    pub completed: Cell<u32>,
}
impl Motion {
    pub fn cancel(&self) {
        let was_active = self.is_active();
        self.generation.set(self.generation.get().wrapping_add(1));
        self.claimed.set(false);
        self.flying.set(false);
        for weak in self.hidden.borrow_mut().drain(..) {
            if let Some(w) = weak.upgrade() {
                set_cover_opacity(&w, 1.);
            }
        }
        self.layer.imp().frame.take();
        self.layer.queue_draw();
        self.pending.take();
        self.requested.take();
        if was_active {
            // Drain any ArtCache results deferred while the cover was flying.
            crate::wake::rearm();
        }
    }
    /// Pin the outgoing cover on the overlay immediately so there is no blank frame
    /// while the destination view is laid out.
    pub fn stage(&self, anchor: Anchor) {
        if !gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations()) {
            return;
        }
        self.claimed.set(false);
        self.layer.imp().frame.replace(Some(Frame {
            image: anchor.image.clone(),
            bounds: anchor.bounds,
            pose: anchor.pose,
        }));
        self.pending.replace(Some(anchor));
        self.layer.queue_draw();
    }
    pub fn anchor(&self, key: String, picture: &gtk::Picture) -> Option<Anchor> {
        if !picture.is_mapped() {
            return None;
        }
        let bounds = picture.compute_bounds(&self.layer)?;
        if bounds.width() < 1.
            || bounds.height() < 1.
            || bounds.x() < -bounds.width()
            || bounds.y() < -bounds.height()
            || bounds.y() > self.layer.height() as f32
        {
            return None;
        }
        let pose = crate::scene::parent_sleeve(picture.upcast_ref())
            .map_or((0., 0., 0., 0.), |s| s.visual_pose());
        let sc = 1. + pose.2 * 0.035;
        let dy = -pose.2 * 12.;
        let cx = bounds.x() + bounds.width() * 0.5;
        let cy = bounds.y() + bounds.height() * 0.5 + dy;
        let w = bounds.width() * sc;
        let h = bounds.height() * sc;
        Some(Anchor {
            key,
            bounds: graphene::Rect::new(cx - w * 0.5, cy - h * 0.5, w, h),
            image: picture.paintable()?,
            pose,
        })
    }
    pub fn animate(
        self: &std::rc::Rc<Self>,
        from: Anchor,
        picture: &gtk::Picture,
        duration_ms: u32,
        initial_clock: Option<&gdk::FrameClock>,
    ) {
        if !gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations()) {
            self.cancel();
            return;
        }
        let Some(initial_to) = picture.compute_bounds(&self.layer) else {
            self.cancel();
            return;
        };
        if initial_to.width() <= 0. || initial_to.height() <= 0. {
            self.cancel();
            return;
        }
        let duration_us = (duration_ms as i64) * 1000;
        let dest_rest =
            crate::scene::parent_sleeve(picture.upcast_ref()).map_or(0., |s| s.rest_angle());
        self.started.set(self.started.get() + 1);
        self.flying.set(true);
        let size = (self.layer.width(), self.layer.height());
        {
            let mut hidden = self.hidden.borrow_mut();
            if !hidden.iter().any(|w| w.upgrade().as_ref() == Some(picture)) {
                hidden.push(picture.downgrade());
            }
        }
        set_cover_opacity(picture, 0.);
        let dest = picture.downgrade();
        let last_to = Cell::new(initial_to);
        let elapsed_us = Cell::new(0i64);
        let last_us = Cell::new(None::<i64>);
        let generation = self.generation.get();
        let write_frame = |m: &Motion, progress: f32| {
            let to = if let Some(p) = dest.upgrade().filter(|p| p.is_mapped()) {
                p.compute_bounds(&m.layer)
                    .filter(|r| r.width() > 0. && r.height() > 0.)
                    .inspect(|r| last_to.set(*r))
                    .unwrap_or_else(|| last_to.get())
            } else {
                last_to.get()
            };
            let lerp = |a, b| a + (b - a) * progress;
            let bounds = graphene::Rect::new(
                lerp(from.bounds.x(), to.x()),
                lerp(from.bounds.y(), to.y()),
                lerp(from.bounds.width(), to.width()),
                lerp(from.bounds.height(), to.height()),
            );
            let pose = (
                lerp(from.pose.0, 0.),
                lerp(from.pose.1, 0.),
                lerp(from.pose.2, 0.),
                lerp(from.pose.3, dest_rest),
            );
            // Keep the outgoing paintable for the full 210ms flight to avoid mid-flight
            // texture swaps or integer aspect-ratio jumps.
            m.layer.imp().frame.replace(Some(Frame {
                image: from.image.clone(),
                bounds,
                pose,
            }));
            m.layer.queue_draw();
        };
        if let Some(clock) = initial_clock {
            let first_dt = crate::scene::clock_refresh_us(clock).clamp(3_333, 12_000);
            elapsed_us.set(first_dt);
            last_us.set(Some(clock.frame_time()));
            write_frame(self, smooth_flight(first_dt as f32 / duration_us as f32));
        }
        let weak = std::rc::Rc::downgrade(self);
        self.layer.add_tick_callback(move |_, clock| {
            let Some(m) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if m.generation.get() != generation || !m.flying.get() {
                return glib::ControlFlow::Break;
            }
            if !gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations())
                || (m.layer.width(), m.layer.height()) != size
            {
                m.cancel();
                return glib::ControlFlow::Break;
            }
            let now = clock.frame_time();
            let max_dt = (crate::scene::clock_refresh_us(clock) * 2).clamp(8_500, 34_000);
            let dt = match last_us.replace(Some(now)) {
                Some(prev) => (now - prev).clamp(0, max_dt),
                None => crate::scene::clock_refresh_us(clock).clamp(3_333, 12_000),
            };
            let elapsed = elapsed_us.get().saturating_add(dt);
            elapsed_us.set(elapsed);
            if elapsed >= duration_us {
                m.completed.set(m.completed.get() + 1);
                m.cancel();
                return glib::ControlFlow::Break;
            }
            let t = smooth_flight(elapsed as f32 / duration_us as f32);
            let to = if let Some(p) = dest.upgrade().filter(|p| p.is_mapped()) {
                p.compute_bounds(&m.layer)
                    .filter(|r| r.width() > 0. && r.height() > 0.)
                    .inspect(|r| last_to.set(*r))
                    .unwrap_or_else(|| last_to.get())
            } else {
                last_to.get()
            };
            let lerp = |a, b| a + (b - a) * t;
            let bounds = graphene::Rect::new(
                lerp(from.bounds.x(), to.x()),
                lerp(from.bounds.y(), to.y()),
                lerp(from.bounds.width(), to.width()),
                lerp(from.bounds.height(), to.height()),
            );
            let pose = (
                lerp(from.pose.0, 0.),
                lerp(from.pose.1, 0.),
                lerp(from.pose.2, 0.),
                lerp(from.pose.3, dest_rest),
            );
            m.layer.imp().frame.replace(Some(Frame {
                image: from.image.clone(),
                bounds,
                pose,
            }));
            m.layer.queue_draw();
            glib::ControlFlow::Continue
        });
    }
    /// Hide the destination immediately and begin flying once its bounds are ready
    /// (waiting briefly for scroll restoration only when returning to a scrolled grid).
    pub fn arrive(
        self: &std::rc::Rc<Self>,
        key: String,
        picture: &gtk::Picture,
        wait_scroll: bool,
    ) {
        if self.claimed.get()
            || !gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations())
            || !self.pending.borrow().as_ref().is_some_and(|a| a.key == key)
        {
            return;
        }
        self.claimed.set(true);
        set_cover_opacity(picture, 0.);
        {
            let mut hidden = self.hidden.borrow_mut();
            if !hidden.iter().any(|w| w.upgrade().as_ref() == Some(picture)) {
                hidden.push(picture.downgrade());
            }
        }
        let weak = std::rc::Rc::downgrade(self);
        let destination = picture.downgrade();
        let generation = self.generation.get();
        let ticks = Cell::new(0u16);
        let start_us = Cell::new(None::<i64>);
        let prev_y = Cell::new(None::<f32>);
        self.layer.add_tick_callback(move |_, clock| {
            let Some(m) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if m.generation.get() != generation {
                return glib::ControlFlow::Break;
            }
            let now = clock.frame_time();
            let started = match start_us.get() {
                Some(s) => s,
                None => {
                    start_us.set(Some(now));
                    now
                }
            };
            let elapsed_us = now.saturating_sub(started);
            ticks.set(ticks.get().saturating_add(1));
            let t = ticks.get();
            if let Some(p) = destination
                .upgrade()
                .filter(|p| p.is_mapped() && p.widget_name() == format!("cover:{key}"))
            {
                if let Some(bounds) = p
                    .compute_bounds(&m.layer)
                    .filter(|b| b.width() > 0. && b.height() > 0.)
                {
                    let stable = if wait_scroll {
                        let prev = prev_y.replace(Some(bounds.y()));
                        (t >= 2 && prev.is_some_and(|y| (y - bounds.y()).abs() < 1.0))
                            || (t >= 2 && elapsed_us >= 45_000)
                    } else {
                        true
                    };
                    if stable {
                        let offscreen = bounds.y() + bounds.height() < 0.
                            || bounds.y() > m.layer.height() as f32
                            || bounds.x() + bounds.width() < 0.
                            || bounds.x() > m.layer.width() as f32;
                        if offscreen {
                            m.cancel();
                        } else if let Some(anchor) = m.pending.take() {
                            m.animate(anchor, &p, 210, Some(clock));
                        } else {
                            m.cancel();
                        }
                        return glib::ControlFlow::Break;
                    }
                }
            }
            if t >= 6 && elapsed_us >= 160_000 {
                m.cancel();
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
        self.layer.queue_draw();
    }

    pub fn is_active(&self) -> bool {
        self.flying.get()
            || !self.hidden.borrow().is_empty()
            || self.pending.borrow().is_some()
            || self.layer.imp().frame.borrow().is_some()
    }
    /// A filtered or off-screen destination may never bind. Release its anchor
    /// even when no cell calls arrive(), without leaving an idle timer running.
    pub fn expire_pending(self: &std::rc::Rc<Self>) {
        if self.pending.borrow().is_none() && self.layer.imp().frame.borrow().is_none() {
            return;
        }
        let weak = std::rc::Rc::downgrade(self);
        let generation = self.generation.get();
        let frames = Cell::new(0u16);
        let start_us = Cell::new(None::<i64>);
        self.layer.add_tick_callback(move |_, clock| {
            let Some(m) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if generation != m.generation.get() || m.flying.get() {
                return glib::ControlFlow::Break;
            }
            if m.pending.borrow().is_none() && m.layer.imp().frame.borrow().is_none() {
                return glib::ControlFlow::Break;
            }
            let now = clock.frame_time();
            let started = match start_us.get() {
                Some(s) => s,
                None => {
                    start_us.set(Some(now));
                    now
                }
            };
            let elapsed_us = now.saturating_sub(started);
            frames.set(frames.get().saturating_add(1));
            if frames.get() >= 6 && elapsed_us >= 160_000 {
                m.cancel();
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_flight_is_monotonic_and_bounded_at_300hz() {
        assert_eq!(smooth_flight(0.), 0.);
        assert_eq!(smooth_flight(1.), 1.);
        let mut prev = 0.;
        let steps = 300;
        for i in 1..=steps {
            let u = i as f32 / steps as f32;
            let v = smooth_flight(u);
            assert!(v >= prev, "non-monotonic at u={u}: {v} < {prev}");
            assert!(v - prev < 0.03, "step too large at u={u}: {}", v - prev);
            prev = v;
        }
    }
}
