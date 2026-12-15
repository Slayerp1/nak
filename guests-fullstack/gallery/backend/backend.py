import argparse
import json
import os
import re
import socket
import socketserver
import struct
import sys
import threading
import time
import urllib.parse
import zlib

WIRE_OP_QUERY = 4
WIRE_OP_ACTION = 5
WIRE_OP_STREAM = 6
OUTCOME_OK = 0
OUTCOME_APP_ERROR = 1
CONTENT_BYTES = 0
CONTENT_UTF8 = 1
UNKNOWN_LENGTH = 0xFFFF_FFFF
REQUEST_HEADER = struct.Struct("<BBHHHHHI")
RESPONSE_HEADER = struct.Struct("<BBHII")
MAX_PATH_BYTES = 4096
MAX_META_BYTES = 4352
MAX_COMMENT_BYTES = 280
MAX_COMMENTS_PER_PHOTO = 30
MAX_ACTION_BODY = 4096
MAX_DRAIN_BODY = 1024 * 1024
DRAIN_CHUNK_BYTES = 65536
STREAM_WRITE_TIMEOUT = 2.0
SPACES = b" \t\n\r\x0b\x0c"
EDGE_PUNCTUATION = "()[]{}<>\"',.;:!?"
REACTIONS = ("like", "love", "wow")
OP_NAMES = {WIRE_OP_QUERY: "QUERY", WIRE_OP_ACTION: "ACTION", WIRE_OP_STREAM: "STREAM"}
GENERATED_SIZE = (360, 240)
RING_COLORS = ((40, 90, 200), (230, 120, 40), (240, 220, 210))
PHOTOS = (
    {"id": "photo-1", "path": "/photos/photo-1.jpg", "title": "Colorful reflections", "tags": ("abstract", "texture"), "size": (1277, 1920)},
    {"id": "photo-2", "path": "/photos/photo-2.jpg", "title": "Norwegian Orange", "tags": ("city", "buildings"), "size": (1920, 1278)},
    {"id": "photo-3", "path": "/photos/photo-3-exif-turn.jpg", "title": "Mountainpeaks", "tags": ("nature", "mountains"), "size": (1372, 1920)},
    {"id": "photo-4", "path": "/photos/photo-4.jpg", "title": "Resting horses", "tags": ("nature", "animals", "mountains"), "size": (1920, 1277)},
    {"id": "photo-5", "path": "/photos/photo-5.jpg", "title": "Flower stand", "tags": ("city", "flowers"), "size": (1920, 1277)},
    {"id": "photo-6", "path": "/photos/photo-6.webp", "title": "Aquarium", "tags": ("animals", "water"), "size": (1920, 1277)},
    {"id": "photo-7", "path": "/photos/photo-7.jpg", "title": "Old arcade sign", "tags": ("city", "texture"), "size": (1920, 1277)},
    {"id": "gen-rings", "path": "/gen/rings.png", "title": "Rings", "tags": ("generated", "abstract"), "size": GENERATED_SIZE},
    {"id": "gen-sunset", "path": "/gen/sunset.png", "title": "Sunset", "tags": ("generated", "nature"), "size": GENERATED_SIZE},
    {"id": "gen-checker", "path": "/gen/checker.png", "title": "Checker", "tags": ("generated", "texture"), "size": GENERATED_SIZE},
)
PHOTO_IDS = {photo["id"] for photo in PHOTOS}


def main():
    parser = argparse.ArgumentParser(description="Backend of the gallery app, served behind nakd --upstream.")
    parser.add_argument("--data", required=True, help="folder that keeps the comments and reactions")
    parser.add_argument("--port", type=int, default=9702, help="TCP port on 127.0.0.1 (default 9702)")
    default_words = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "wordlist.txt")
    parser.add_argument("--words", default=default_words, help="word list of the comment filter")
    args = parser.parse_args()

    os.makedirs(args.data, exist_ok=True)
    with open(args.words, encoding="utf-8") as file:
        word_list = WordList(file.read())
    store = Store(os.path.join(args.data, "gallery.json"))
    hub = Hub(store)
    server = GalleryServer(("127.0.0.1", args.port), store, hub, word_list)
    print(f"gallery backend on 127.0.0.1:{args.port}, data in {os.path.abspath(args.data)}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


class WordList:
    def __init__(self, text):
        self.words = read_section(text, "[words]")
        self.tlds = {entry.lower() for entry in read_section(text, "[tlds]")}

    def judge(self, text):
        data = text.encode("utf-8")
        if all(byte in SPACES for byte in data):
            return "Comment refused because it is empty."
        if len(data) > MAX_COMMENT_BYTES:
            return f"Comment refused because it is longer than {MAX_COMMENT_BYTES} bytes."
        for token in re.split("[ \t\n\r\x0b\x0c]", text):
            token = token.strip(EDGE_PUNCTUATION)
            if not token:
                continue
            reason = self.find_address(token)
            if reason:
                return reason
        for match in re.finditer(rb"[A-Za-z0-9]+", data):
            if self.is_blocked_word(match.group().lower()):
                return "Comment refused because it contains a blocked word."
        return None

    def find_address(self, token):
        data = token.encode("utf-8")
        if b"://" in data or data[:4].lower() == b"www.":
            return f"Comment refused because it contains the link {token}."
        at = data.rfind(b"@")
        if at > 0 and self.is_domain(data[at + 1:]):
            return f"Comment refused because it contains the email address {token}."
        if self.is_domain(data.split(b"/", 1)[0]):
            return f"Comment refused because it contains the link {token}."
        return None

    def is_domain(self, host):
        labels = host.split(b".")
        for label in labels:
            if not label or not all(chr(byte).isascii() and (chr(byte).isalnum() or byte == ord("-")) for byte in label):
                return False
        return len(labels) >= 2 and labels[-1].lower().decode("ascii") in self.tlds

    def is_blocked_word(self, word):
        for entry in self.words:
            entry = entry.lower().encode("ascii")
            if entry.endswith(b"*"):
                if word.startswith(entry[:-1]):
                    return True
            elif word == entry:
                return True
        return False


class Store:
    def __init__(self, path):
        self.path = path
        self.lock = threading.Lock()
        self.seq = 1
        self.comments = {photo: [] for photo in PHOTO_IDS}
        self.reactions = {photo: dict.fromkeys(REACTIONS, 0) for photo in PHOTO_IDS}
        self.load()

    def load(self):
        try:
            with open(self.path, encoding="utf-8") as file:
                saved = json.load(file)
        except FileNotFoundError:
            return
        saved_at = int(os.path.getmtime(self.path))
        for photo, comments in saved.get("comments", {}).items():
            if photo in PHOTO_IDS:
                comments = [read_comment(comment, saved_at) for comment in comments]
                self.comments[photo] = comments[-MAX_COMMENTS_PER_PHOTO:]
        for photo, counts in saved.get("reactions", {}).items():
            if photo in PHOTO_IDS:
                for kind in REACTIONS:
                    self.reactions[photo][kind] = int(counts.get(kind, 0))

    def add_comment(self, photo, text):
        with self.lock:
            comments = self.comments[photo]
            comments.append({"at": int(time.time()), "text": re.sub("[\t\r\n]", " ", text)})
            del comments[:-MAX_COMMENTS_PER_PHOTO]
            self.seq += 1
            self.save()

    def count_comments(self, photo):
        with self.lock:
            return len(self.comments[photo])

    def add_reaction(self, photo, kind):
        with self.lock:
            self.reactions[photo][kind] += 1
            self.seq += 1
            self.save()

    def write_snapshot(self, photo):
        with self.lock:
            seq = self.seq
            lines = [f"R\t{kind}\t{self.reactions[photo][kind]}" for kind in REACTIONS]
            lines += [f"C\t{format_time(comment['at'])}\t{comment['text']}" for comment in self.comments[photo]]
        return seq, lines

    def save(self):
        temporary = self.path + ".tmp"
        with open(temporary, "w", encoding="utf-8") as file:
            json.dump({"comments": self.comments, "reactions": self.reactions}, file, ensure_ascii=False)
        os.replace(temporary, self.path)


class Subscriber:
    def __init__(self, conn):
        self.conn = conn
        self.lock = threading.Lock()
        self.seq = 0
        self.closed = False

    def send(self, seq, message):
        with self.lock:
            if self.closed:
                return False
            if seq < self.seq:
                return True
            self.seq = seq
            try:
                send_message(self.conn, message)
                return True
            except OSError:
                self.closed = True
                shutdown_both(self.conn)
                return False


class Hub:
    def __init__(self, store):
        self.store = store
        self.lock = threading.Lock()
        self.subscribers = {}

    def subscribe(self, photo, subscriber):
        with self.lock:
            self.subscribers.setdefault(photo, set()).add(subscriber)
        seq, message = self.format_snapshot(photo)
        if not subscriber.send(seq, message):
            self.unsubscribe(photo, subscriber)

    def unsubscribe(self, photo, subscriber):
        with self.lock:
            self.subscribers.get(photo, set()).discard(subscriber)

    def publish(self, photo):
        with self.lock:
            subscribers = list(self.subscribers.get(photo, ()))
        if not subscribers:
            return
        seq, message = self.format_snapshot(photo)
        dead = [subscriber for subscriber in subscribers if not subscriber.send(seq, message)]
        if dead:
            with self.lock:
                group = self.subscribers.get(photo)
                if group is not None:
                    for subscriber in dead:
                        group.discard(subscriber)

    def format_snapshot(self, photo):
        seq, lines = self.store.write_snapshot(photo)
        return seq, "\n".join([f"L\t{photo}"] + lines).encode("utf-8")


class GalleryServer(socketserver.ThreadingTCPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address, store, hub, word_list):
        super().__init__(address, GalleryHandler)
        self.store = store
        self.hub = hub
        self.word_list = word_list
        self.images = {}
        self.images_lock = threading.Lock()


class GalleryHandler(socketserver.BaseRequestHandler):
    def handle(self):
        conn = self.request
        try:
            while (header := recv_exact(conn, REQUEST_HEADER.size)) is not None:
                _version, op, _flags, _content, _slug, path_len, meta_len, body_len = REQUEST_HEADER.unpack(header)
                if path_len == 0 or path_len > MAX_PATH_BYTES or meta_len > MAX_META_BYTES:
                    return
                head = recv_exact(conn, path_len + meta_len)
                if head is None:
                    return
                path = head[:path_len].decode("utf-8", "replace")
                print(f"{time.strftime('%H:%M:%S')} {OP_NAMES.get(op, op)} {path}", flush=True)
                if op != WIRE_OP_ACTION and body_len != 0:
                    reply_error(conn, 400, "Unexpected request body.")
                    shutdown_write(conn)
                    return
                if op == WIRE_OP_STREAM:
                    self.follow(path)
                    return
                if op == WIRE_OP_QUERY:
                    self.answer_query(path)
                elif op == WIRE_OP_ACTION:
                    if body_len > MAX_ACTION_BODY:
                        reason = f"Comment refused because it is longer than {MAX_COMMENT_BYTES} bytes."
                        if body_len <= MAX_DRAIN_BODY:
                            if not discard_exact(conn, body_len):
                                return
                            reply_error(conn, 413, reason)
                            continue
                        reply_error(conn, 413, reason)
                        shutdown_write(conn)
                        return
                    body = recv_exact(conn, body_len)
                    if body is None:
                        return
                    self.answer_action(path, body)
                else:
                    reply_error(conn, 400, "Unknown operation.")
        except (ConnectionResetError, ConnectionAbortedError, BrokenPipeError, TimeoutError):
            return

    def answer_query(self, path):
        route = urllib.parse.urlsplit(path)
        if route.path.startswith("/gen/") and route.path.endswith(".png"):
            image = self.read_generated(route.path[len("/gen/"):-len(".png")])
            if image is None:
                reply_error(self.request, 404, "Unknown picture.")
            else:
                reply(self.request, OUTCOME_OK, CONTENT_BYTES, 200, image)
            return
        if route.path != "/":
            reply_error(self.request, 404, "Unknown page.")
            return
        params = dict(urllib.parse.parse_qsl(route.query))
        reply(self.request, OUTCOME_OK, CONTENT_UTF8, 200, self.format_page(params.get("tag", ""), params.get("photo", "")))

    def answer_action(self, path, body):
        parts = path.split("?", 1)[0].strip("/").split("/")
        store, hub = self.server.store, self.server.hub
        if len(parts) == 2 and parts[0] == "comment" and parts[1] in PHOTO_IDS:
            try:
                text = body.decode("utf-8")
            except UnicodeDecodeError:
                reply_error(self.request, 400, "Comment refused because it is not UTF-8 text.")
                return
            reason = self.server.word_list.judge(text)
            if reason:
                reply_error(self.request, 422, reason)
                return
            store.add_comment(parts[1], text)
            hub.publish(parts[1])
            reply(self.request, OUTCOME_OK, CONTENT_UTF8, 200, b"saved")
            return
        if len(parts) == 3 and parts[0] == "react" and parts[1] in PHOTO_IDS and parts[2] in REACTIONS:
            store.add_reaction(parts[1], parts[2])
            hub.publish(parts[1])
            reply(self.request, OUTCOME_OK, CONTENT_UTF8, 200, b"saved")
            return
        reply_error(self.request, 404, "Unknown action.")

    def follow(self, path):
        parts = path.split("?", 1)[0].strip("/").split("/")
        conn = self.request
        if len(parts) != 2 or parts[0] != "live" or parts[1] not in PHOTO_IDS:
            reply_error(conn, 404, "Unknown photo.")
            return
        photo = parts[1]
        conn.settimeout(STREAM_WRITE_TIMEOUT)
        conn.sendall(RESPONSE_HEADER.pack(OUTCOME_OK, 0, CONTENT_UTF8, 200, UNKNOWN_LENGTH))
        subscriber = Subscriber(conn)
        self.server.hub.subscribe(photo, subscriber)
        try:
            while not subscriber.closed:
                try:
                    if not conn.recv(4096):
                        break
                except TimeoutError:
                    continue
        except OSError:
            pass
        finally:
            self.server.hub.unsubscribe(photo, subscriber)

    def format_page(self, tag, selected):
        store = self.server.store
        tags = sorted({name for photo in PHOTOS for name in photo["tags"]})
        lines = [f"T\t{name}" for name in tags]
        for photo in PHOTOS:
            if not tag or tag in photo["tags"]:
                lines.append(format_photo("P", photo, store.count_comments(photo["id"])))
        for photo in PHOTOS:
            if photo["id"] == selected:
                _seq, snapshot = store.write_snapshot(selected)
                lines.append(format_photo("S", photo, store.count_comments(selected)))
                lines += snapshot
        return "\n".join(lines).encode("utf-8")

    def read_generated(self, name):
        if name not in GENERATORS:
            return None
        with self.server.images_lock:
            if name not in self.server.images:
                self.server.images[name] = write_png(*GENERATED_SIZE, GENERATORS[name])
            return self.server.images[name]


def read_section(text, header):
    entries = []
    is_inside = False
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("["):
            is_inside = line == header
            continue
        if is_inside:
            entries.append(line)
    return entries


def format_photo(kind, photo, comments):
    width, height = photo["size"]
    return f"{kind}\t{photo['id']}\t{photo['path']}\t{photo['title']}\t{', '.join(photo['tags'])}\t{comments}\t{width}\t{height}"


def read_comment(comment, saved_at):
    if isinstance(comment, dict):
        return {"at": int(comment.get("at", saved_at)), "text": str(comment.get("text", ""))}
    return {"at": saved_at, "text": str(comment)}


def format_time(at):
    return time.strftime("%d %b %H:%M", time.localtime(at))


def recv_exact(conn, size):
    buffer = bytearray()
    while len(buffer) < size:
        chunk = conn.recv(size - len(buffer))
        if not chunk:
            return None
        buffer.extend(chunk)
    return bytes(buffer)


def discard_exact(conn, size):
    remaining = size
    while remaining > 0:
        chunk = conn.recv(min(DRAIN_CHUNK_BYTES, remaining))
        if not chunk:
            return False
        remaining -= len(chunk)
    return True


def shutdown_write(conn):
    try:
        conn.shutdown(socket.SHUT_WR)
    except OSError:
        pass


def shutdown_both(conn):
    try:
        conn.shutdown(socket.SHUT_RDWR)
    except OSError:
        pass


def reply(conn, outcome, content, code, body):
    conn.sendall(RESPONSE_HEADER.pack(outcome, 0, content, code, len(body)) + body)


def reply_error(conn, code, reason):
    reply(conn, OUTCOME_APP_ERROR, CONTENT_UTF8, code, reason.encode("utf-8"))


def send_message(conn, message):
    conn.sendall(struct.pack("<I", len(message)) + message)


def write_png(width, height, paint):
    rows = bytearray()
    for y in range(height):
        rows.append(0)
        for x in range(width):
            rows.extend(paint(x / width, y / height))
    chunks = [
        (b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)),
        (b"IDAT", zlib.compress(bytes(rows), 9)),
        (b"IEND", b""),
    ]
    png = bytearray(b"\x89PNG\r\n\x1a\n")
    for kind, data in chunks:
        png += struct.pack(">I", len(data)) + kind + data
        png += struct.pack(">I", zlib.crc32(kind + data) & 0xFFFF_FFFF)
    return bytes(png)


def paint_rings(u, v):
    distance = ((u - 0.5) ** 2 + ((v - 0.5) * 0.66) ** 2) ** 0.5
    color = RING_COLORS[int(distance * 24) % len(RING_COLORS)]
    shade = max(0, 255 - int(distance * 300))
    return tuple(channel * shade // 255 for channel in color)


def paint_sunset(u, v):
    if ((u - 0.5) ** 2 + ((v - 0.62) * 0.66) ** 2) ** 0.5 < 0.12 and v < 0.62:
        return 255, 214, 120
    if v > 0.62:
        return 30, int(30 + 40 * (1 - v)), int(60 + 60 * (1 - v))
    return int(250 - 120 * (1 - v)), int(110 + 60 * v), int(140 + 60 * (1 - v))


def paint_checker(u, v):
    is_dark = (int(u * 12) + int(v * 8)) % 2 == 0
    base = int(80 + 120 * u)
    return (base // 3, base // 2, base) if is_dark else (240, 236, int(200 + 40 * v))


GENERATORS = {"rings": paint_rings, "sunset": paint_sunset, "checker": paint_checker}

if __name__ == "__main__":
    sys.exit(main())
