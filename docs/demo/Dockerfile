# Records the README demo from made-up repos, with the released regatta:
#   docker build -t regatta-demo docs/demo && docker run --rm -v "$PWD/docs/demo:/out" regatta-demo
FROM ghcr.io/charmbracelet/vhs
ARG REGATTA_VERSION=0.1.0
ENV HOME=/home/sam PATH="/home/sam/.cargo/bin:$PATH"
RUN apt-get update && apt-get install -y --no-install-recommends git curl ca-certificates xz-utils && rm -rf /var/lib/apt/lists/* \
 && mkdir -p "$HOME" \
 && curl -fsSL "https://github.com/sarvesh4396/regatta/releases/download/v${REGATTA_VERSION}/regatta-installer.sh" | sh
COPY repos.sh demo.tape /demo/
RUN bash /demo/repos.sh
WORKDIR /out
ENTRYPOINT ["vhs", "/demo/demo.tape"]
