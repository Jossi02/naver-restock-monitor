FROM rust:1.94-bookworm AS build
WORKDIR /src/rust
COPY rust/Cargo.toml rust/Cargo.lock rust/build.rs ./
COPY rust/src/ ./src/
COPY config.example.yaml /src/config.example.yaml
RUN cargo test --locked --release --lib --no-run -j 2 \
 && cp "$(find target/release/deps -type f -executable -name 'restock_v2-*')" /tmp/replay \
 && /tmp/replay --list | grep -q 'browser::replay::headed_page_restock: test' \
 && cargo build --locked --release --bin restock-v2 -j 2

FROM python:3.12-slim-bookworm
# Full Chrome for Testing and ChromeDriver from the same stable release.
ARG CHROME=159.0.8154.112
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl unzip xvfb xauth fonts-noto-cjk \
    libasound2 libatk-bridge2.0-0 libatk1.0-0 libcups2 libdbus-1-3 libdrm2 libgbm1 \
    libgtk-3-0 libnspr4 libnss3 libx11-xcb1 libxcomposite1 libxdamage1 libxfixes3 \
    libxkbcommon0 libxrandr2 libxss1 \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home --uid 10001 restock \
 && for tool in chrome chromedriver; do \
      curl -fsSL --retry 3 "https://storage.googleapis.com/chrome-for-testing-public/${CHROME}/linux64/${tool}-linux64.zip" -o /tmp/tool.zip \
      && unzip -q /tmp/tool.zip -d /opt && rm /tmp/tool.zip || exit 1; \
    done \
 && /opt/chrome-linux64/chrome --version && /opt/chromedriver-linux64/chromedriver --version
COPY --from=build /src/rust/target/release/restock-v2 /usr/local/bin/restock-v2
COPY --from=build /tmp/replay /usr/local/bin/replay
ENV CHROME_BINARY=/opt/chrome-linux64/chrome CHROMEDRIVER_PATH=/opt/chromedriver-linux64/chromedriver
