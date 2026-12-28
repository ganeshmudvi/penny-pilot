# Only Postgres's client tools: backups are checked on the database server itself.
FROM alpine:3.22
# The same major version as the database: an older pg_dump refuses a newer server. The rest is what backup.sh uses.
RUN apk add --no-cache postgresql16-client rclone ca-certificates bash coreutils findutils diffutils flock grep && mkdir /backups
COPY --chmod=755 backup.sh /usr/local/bin/backup
ENTRYPOINT ["backup"]
CMD ["daily"]
