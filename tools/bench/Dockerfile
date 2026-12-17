# A Linux box shaped like CI's ubuntu-latest runner, for timing the test
# suite the same way on any PC. Run it with tools/bench/compose.yml.
FROM ubuntu:24.04
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl git unzip zip build-essential time \
 && rm -rf /var/lib/apt/lists/*
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --component rustfmt,clippy
ENV PATH=/root/.cargo/bin:$PATH
RUN git config --global user.name bench && git config --global user.email bench@example.invalid \
 && git config --global --add safe.directory '*'
WORKDIR /work
