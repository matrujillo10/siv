CREATE TABLE albums (
    id BIGINT PRIMARY KEY
);

CREATE TABLE photos (
    id BIGINT PRIMARY KEY,
    album_id BIGINT REFERENCES albums(id)
);
