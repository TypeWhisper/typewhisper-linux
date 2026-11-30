#!/usr/bin/env bash
# Starts a Plasma Wayland session whose KWin renders to a virtual output, through
# Plasma's own systemd units, so portals and kglobalacceld run as in a real session.
set -euo pipefail

XDG_RUNTIME_DIR="/run/user/$(id -u)"
export XDG_RUNTIME_DIR
export DBUS_SESSION_BUS_ADDRESS="unix:path=${XDG_RUNTIME_DIR}/bus"
loginctl enable-linger "$USER"

# KWin composites only with a render node, and the VM has none. Without
# compositing, KWin sends a window no frame callbacks after its first frames,
# so GTK stops laying it out: a page opened later keeps a size of zero, and
# Tab, which GTK orders by position, skips most of the page. vgem gives KWin
# a render node for llvmpipe.
if ! compgen -G "/dev/dri/renderD*" >/dev/null; then
  sudo -n modprobe vgem
  sudo -n udevadm settle
fi
sudo -n chmod a+rw /dev/dri/card* /dev/dri/renderD*

dropin="${HOME}/.config/systemd/user/plasma-kwin_wayland.service.d"
mkdir -p "${dropin}"
cat > "${dropin}/headless.conf" <<'UNIT'
[Service]
ExecStart=
ExecStart=/usr/bin/kwin_wayland_wrapper --xwayland --virtual --width 1280 --height 800 --no-lockscreen
UNIT
systemctl --user daemon-reload

systemctl --user set-environment XDG_CURRENT_DESKTOP=KDE XDG_SESSION_DESKTOP=KDE \
  XDG_SESSION_TYPE=wayland KDE_FULL_SESSION=true KDE_SESSION_VERSION=6 \
  WAYLAND_DISPLAY=wayland-1 QT_QPA_PLATFORM=wayland
systemctl --user start pipewire.socket pipewire-pulse.socket wireplumber.service || true
systemctl --user start plasma-workspace-wayland.target

compositing() {
  local info
  info="$(busctl --user call org.kde.KWin /KWin org.kde.KWin supportInformation 2>/dev/null)" &&
    [[ "${info}" == *"Compositing is active"* ]]
}

# A KWin that is already running takes up the new render node by itself.
for _ in $(seq 1 60); do
  if [ -S "${XDG_RUNTIME_DIR}/wayland-1" ] && compositing; then
    echo "Plasma session ready"
    # GTK in a Flatpak runtime crashes in its Vulkan renderer on vgem.
    echo "Run Flatpak apps with GSK_RENDERER=ngl"
    exit 0
  fi
  sleep 1
done
echo "Plasma session did not become ready" >&2
journalctl --user --since "-2min" --no-pager | tail -30 >&2
exit 1
