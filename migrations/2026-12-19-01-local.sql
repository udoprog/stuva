-- What was installed from this computer is no longer remembered by where it
-- was, which is often somewhere it does not stay, like where downloads go. It
-- is `local:///<sha256>/<name>` instead, which src/source.rs makes. That takes
-- decoding and encoding what it is called, so it is done by src/db.rs once the
-- database is opened, along with the rest of what that converts.
PRAGMA user_version = 1;
