# The contacts that SnappyMail and RainLoop keep in SQLite files, one for all users or one for each: rows as webmail.sh
# has them. It runs as the user who owns the files.
import glob, os, re, sqlite3, sys
from urllib.parse import quote
folder, shared, part, login = sys.argv[1:5]
after, limit, room, most = map(int, sys.argv[5:9])
domains = sys.argv[9:]


def say(kind, *words):
    # A text goes out in hexadecimal, a number as it is.
    print(kind, *[int(w) if isinstance(w, int) else str(w).encode('utf-8', 'replace').hex() for w in words], sep='\t')


def ascii_name(domain):
    try:
        return domain.encode('idna').decode().lower()
    except UnicodeError:
        return domain.lower()


def named(email):
    # What a file name may not hold is written as `#<hexadecimal>-` there.
    return re.sub(r'[#|\\?*<":>+\[\]/&]+', lambda m: '#%s-' % m.group().encode().hex(), email.rpartition('@')[0])


def files():
    # Each file with the folder of the one user it is of.
    if shared == '1':
        return [(folder + '/AddressBook.sqlite', None)]
    found = []
    for file in sorted(glob.glob(glob.escape(folder) + '/storage/*/*/AddressBook.sqlite')):
        domain, own = file.lower().split('/')[-3:-1]
        if ascii_name(domain) in domains and (part != 'page' or own == named(login)):
            found.append((file, own))
    return found


def opened(file):
    db = sqlite3.connect('file:%s?mode=ro' % quote(file), uri=True, timeout=10)
    db.text_factory = lambda raw: raw.decode('utf-8', 'replace')
    return db


users, broken = [], False
for file, own in files():
    # A link could lead to a file that this user can read and those of the webmail cannot.
    inside = os.path.realpath(file).startswith(os.path.realpath(folder) + '/')
    if not inside or not os.path.isfile(file) or os.path.getsize(file) == 0:
        continue
    try:
        db = opened(file)
        # They are made for the first contact.
        if not db.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'rainloop_ab_contacts'").fetchone():
            continue
        for number, email in db.execute('SELECT id_user, LOWER(rl_email) FROM rainloop_users ORDER BY id_user').fetchall():
            mine = email == login if part == 'page' else email.rpartition('@')[2] in domains
            if not mine or own not in (None, named(email)):
                continue
            count, = db.execute('SELECT COUNT(*) FROM rainloop_ab_contacts WHERE id_user = ? AND deleted = 0', (number,)).fetchone()
            size, = db.execute('SELECT COALESCE(SUM(50 + MIN(LENGTH(p.prop_value), ?)), 0) FROM rainloop_ab_contacts c JOIN rainloop_ab_properties p'
                               ' ON p.id_user = c.id_user AND p.id_contact = c.id_contact WHERE c.id_user = ? AND c.deleted = 0', (most, number)).fetchone()
            users.append((size, email, count, file, number))
    except sqlite3.Error:
        broken = True
print('store', 'snappymail', sep='\t')
for at, (size, email, count, file, number) in enumerate(sorted(users), 1):
    follow = part != 'whole' or size <= room
    if follow:
        room -= size
    say('user', at, email, count, 0, 0, 0, follow)
    if part == 'count' or not follow:
        continue
    try:
        db = opened(file)
        for contact, name in db.execute('SELECT id_contact, display FROM rainloop_ab_contacts WHERE id_user = ? AND deleted = 0 AND id_contact > ?'
                                        ' ORDER BY id_contact LIMIT ?', (number, after, limit)).fetchall():
            fields = db.execute("SELECT prop_type, prop_type_str, prop_value FROM rainloop_ab_properties WHERE id_user = ? AND id_contact = ?"
                                " AND prop_value <> '' ORDER BY id_prop", (number, contact)).fetchall()
            large = [len(value.encode('utf-8', 'replace')) > most for _, _, value in fields]
            say('contact', at, contact, name, '', '', '', '', any(large))
            for left, (kind, types, value) in zip(large, fields):
                if not left:
                    say('field', at, contact, kind, types, value)
    except sqlite3.Error:
        broken = True
sys.exit(broken)
