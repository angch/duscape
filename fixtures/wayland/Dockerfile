FROM rust:1-trixie
RUN apt-get update && apt-get install -y --no-install-recommends \
    sway grim wtype wlrctl wl-clipboard jq fontconfig fonts-dejavu-core python3 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 1000 tester
ENV CARGO_TARGET_DIR=/target
COPY inside.sh /usr/local/bin/check-wayland
COPY container.sh /usr/local/bin/run-wayland
ENTRYPOINT ["bash", "/usr/local/bin/run-wayland"]
