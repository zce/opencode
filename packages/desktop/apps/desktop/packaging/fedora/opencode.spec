Name: opencode
Version: %{opencode_version}
Release: 1
Summary: OpenCode desktop client
License: MIT
Requires: libxkbcommon, fontconfig, libwayland-client, libX11, alsa-lib
BuildRequires: desktop-file-utils

%description
OpenCode native desktop client.

%install
install -Dm755 %{desktop_src}/target/release-quick/opencode-desktop %{buildroot}%{_bindir}/opencode
for size in 16 22 24 32 48 64 128 256 512; do
  install -Dm644 %{icon_dir}/${size}.png \
    %{buildroot}%{_datadir}/icons/hicolor/${size}x${size}/apps/opencode.png
done
install -Dm644 %{desktop_src}/apps/desktop/packaging/fedora/ai.opencode.desktop.desktop \
  %{buildroot}%{_datadir}/applications/ai.opencode.desktop.desktop
install -Dm644 %{desktop_src}/apps/desktop/packaging/fedora/opencode-desktop.desktop \
  %{buildroot}%{_datadir}/applications/opencode-desktop.desktop
install -Dm644 %{desktop_src}/LICENSE %{buildroot}%{_docdir}/opencode/LICENSE
install -Dm644 %{desktop_src}/THIRD_PARTY_NOTICES.md %{buildroot}%{_docdir}/opencode/THIRD_PARTY_NOTICES.md
install -d %{buildroot}%{_datadir}/opencode/i18n
install -m644 %{desktop_src}/target/release-quick/i18n/*.txt %{buildroot}%{_datadir}/opencode/i18n/
install -m644 %{desktop_src}/target/release-quick/i18n/*.spans %{buildroot}%{_datadir}/opencode/i18n/
desktop-file-validate %{buildroot}%{_datadir}/applications/ai.opencode.desktop.desktop
desktop-file-validate %{buildroot}%{_datadir}/applications/opencode-desktop.desktop

%files
%{_bindir}/opencode
%{_datadir}/applications/ai.opencode.desktop.desktop
%{_datadir}/applications/opencode-desktop.desktop
%{_datadir}/icons/hicolor/*/apps/opencode.png
%dir %{_docdir}/opencode
%{_docdir}/opencode/LICENSE
%{_docdir}/opencode/THIRD_PARTY_NOTICES.md
%{_datadir}/opencode/i18n
