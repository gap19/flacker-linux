Name:           flacker
Version:        1.1.2
Release:        1%{?dist}
Summary:        Offline high-resolution FLAC player for GNOME
License:        GPL-3.0-or-later AND OFL-1.1
URL:            https://github.com/gap19/flacker-linux
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  rust >= 1.85
BuildRequires:  cargo
BuildRequires:  gcc
BuildRequires:  make
BuildRequires:  pkgconfig(gtk4) >= 4.16
BuildRequires:  pkgconfig(libadwaita-1) >= 1.6
BuildRequires:  pkgconfig(gstreamer-1.0) >= 1.22
BuildRequires:  gstreamer1-plugins-base
BuildRequires:  pkgconfig(sqlite3)
BuildRequires:  pkgconfig(fontconfig)
Requires:       gtk4 >= 4.16
Requires:       libadwaita >= 1.6
Requires:       gstreamer1 >= 1.22
Requires:       gstreamer1-plugins-base
Requires:       gstreamer1-plugins-good
# Versions before 1.0 were packaged as "astracks"; this package replaces them.
Obsoletes:      astracks < 1.0.0
Provides:       astracks = %{version}-%{release}

# Source includes Cargo.lock and vendored crate sources for a network-free build.
%global debug_package %{nil}

%description
FLACker is a native Rust/GTK4/libadwaita music player with an artwork-led
interface. It reads local FLAC metadata, covers and lyrics, supports high
resolution and continuous queues, and integrates with GNOME through MPRIS.
The music library is read-only. No accounts or online services are required.

%prep
%setup -q

%build
export CARGO_HOME="$PWD/.cargo-home"
export CARGO_BUILD_JOBS=2
# Archives have normalized timestamps. Invalidate this package when a caller
# reuses CARGO_TARGET_DIR so Cargo cannot mistake changed source for old input.
cargo clean -p flacker --offline
cargo clean --release -p flacker --offline
cargo build --release --locked --offline

%check
export CARGO_HOME="$PWD/.cargo-home"
cargo test --locked --offline

%install
make install DESTDIR=%{buildroot} PREFIX=%{_prefix}

%files
%license LICENSE LICENSES/
%license %{_datadir}/licenses/flacker/fonts/
%doc README.md CHANGELOG.md SECURITY.md docs/
%{_bindir}/flacker
%{_datadir}/applications/io.github.gap19.FLACker.desktop
%{_datadir}/icons/hicolor/scalable/apps/io.github.gap19.FLACker.svg
%{_datadir}/metainfo/io.github.gap19.FLACker.metainfo.xml

%changelog
* Mon Dec 21 2026 Gabriel Aleixo <gabriel@aleixo.net> - 1.1.2-1
- High-refresh-rate (144–300 Hz) transition overhaul: pre-blurred Stage
  backdrops decoded on artwork workers, zero-copy gdk::MemoryTexture and O(1)
  artwork LRU, cached GSK shadow blurs, VSync FrameClock timing with dt
  clamping, C2-smooth 210 ms cover glide with hover lift/tilt continuity,
  Now playing <-> Album cover transitions, deferred mid-flight texture uploads,
  frame-clock scroll restoration and ballistic meter, and snappier CSS hover.

* Mon Dec 21 2026 Gabriel Aleixo <gabriel@aleixo.net> - 1.1.1-1
- Seamless frame-0 album cover transition (eliminating the empty sleeve box,
  cold hero decode stall and black Stage flash), 4x downsampled backdrop blur,
  zero-alloc Sleeve tilt smoothing, smooth repertoire reveal, high-contrast
  dark-glass stereo meter in Light theme, and dual feature/grid return routing.

* Mon Dec 21 2026 Gabriel Aleixo <gabriel@aleixo.net> - 1.1.0-1
- Instant cached library startup, event-driven playback and artwork pipeline,
  saved playlists manager, consistent artist filters, mute and GNOME shortcuts,
  ballistic stereo meter, editorial edition sheet and MPRIS fixes.

* Thu Oct 01 2026 Gabriel Aleixo <gabriel@aleixo.net> - 1.0.0-1
- First public release.
