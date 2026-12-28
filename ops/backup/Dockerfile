# Same major version as the database: an older pg_dump refuses a newer server.
FROM rclone/rclone:1.71 AS rclone

FROM postgres:16-bookworm
COPY --from=rclone /usr/local/bin/rclone /usr/local/bin/rclone
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY backup.sh /usr/local/bin/backup
RUN chmod 755 /usr/local/bin/backup && mkdir /backups
ENTRYPOINT ["backup"]
CMD ["daily"]
