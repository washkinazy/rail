ARG FEDORA_TAG=45
FROM registry.fedoraproject.org/fedora:${FEDORA_TAG}

RUN dnf -y --setopt=install_weak_deps=False install \
      rust cargo rustfmt clippy gcc pkgconf-pkg-config \
      gtk4-devel gtk4-layer-shell-devel wayland-devel libxkbcommon-devel pam-devel \
      dbus-daemon python3 rpm-build systemd-rpm-macros tar gzip \
    && dnf clean all
