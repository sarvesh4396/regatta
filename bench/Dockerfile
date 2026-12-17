# Reproducible Linux benchmark: regatta vs mani, gita and gfold.
#   docker build -f bench/Dockerfile -t regatta-bench .
#   docker run --rm -v "$PWD/bench-results:/results" regatta-bench 100 500 1000
FROM rust:1-bookworm
ARG MANI_VERSION=0.35.1
RUN apt-get update && apt-get install -y --no-install-recommends python3-pip git && rm -rf /var/lib/apt/lists/* \
 && pip install --break-system-packages gita \
 && cargo install --locked hyperfine gfold \
 && arch="$(dpkg --print-architecture)" \
 && curl -fsSL "https://github.com/alajmo/mani/releases/download/v${MANI_VERSION}/mani_${MANI_VERSION}_linux_${arch}.tar.gz" | tar xz -C /usr/local/bin mani
COPY . /src
RUN cd /src && cargo build --release
WORKDIR /results
ENTRYPOINT ["/src/bench/bench.sh"]
