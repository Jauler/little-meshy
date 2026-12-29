# Only runs the hub. ./dev hub builds the program first.
FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --no-create-home hub
COPY meshy-hub /usr/local/bin/
USER hub
# Also where `meshy-hub invite` and the other commands find it
CMD ["meshy-hub", "run"]
