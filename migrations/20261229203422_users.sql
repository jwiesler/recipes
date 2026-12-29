CREATE TABLE users (
    login TEXT NOT NULL PRIMARY KEY,
    locked BOOLEAN NOT NULL,
    version INTEGER NOT NULL,
    password TEXT NOT NULL
);
