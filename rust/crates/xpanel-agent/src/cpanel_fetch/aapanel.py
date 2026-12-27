# Describes one site of aaPanel, or with no account lists them all, with `domains` each of their names
# as well: the panel's records, what the site's web server really serves, its databases, logins and
# tasks. Runs on the source with the panel's own Python, which holds nothing but the standard
# library here.
import base64, binascii, glob, hashlib, json, os, re, shlex, sqlite3, subprocess, sys, time

@NAMED_FILE@

PANEL = '/www/server/panel/'
# A newer panel keeps a table in a file of its own; an older one has them all in `default.db`.
stores = []
for file in sorted(glob.glob(PANEL + 'data/db/*.db')) + [PANEL + 'data/default.db']:
    store = sqlite3.connect('file:' + file + '?mode=ro', uri=True)
    store.row_factory = sqlite3.Row
    stores.append(store)


def rows(table):
    for store in stores:
        if store.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", (table,)).fetchone():
            return [dict(r) for r in store.execute('SELECT * FROM "%s"' % table)]
    return []


def dns(name):
    # The panel keeps a name as it was typed; a browser asks for its ASCII form.
    name = str(name).strip().lower().rstrip('.')
    try:
        return name.encode('idna').decode()
    except UnicodeError:
        return name


def text_of(path):
    with open(path, encoding='utf-8', errors='replace') as f:
        return f.read()


sites = rows('sites')
domains = rows('domain')
top = [s for s in sites if str(s.get('parent_id') or 0) == '0']


def names_of(site):
    names = []
    for d in domains:
        if d['pid'] == site['id'] and dns(d['name']) not in names:
            names.append(dns(d['name']))
    return names


def title(site):
    # A project of another language is named by hand: its first domain names the account.
    name, names = dns(site['name']), names_of(site)
    name = name if name in names or not names else names[0]
    bare = name[4:] if name.startswith('www.') else ''
    # Here a site answers at `www.` by itself. The bare name can be its mail domain.
    return bare if '.' in bare and bare not in [dns(d['name']) for d in domains] else name


if sys.argv[1:] in ([], ['domains']):
    # The list is waited for: a size that is not known by then stays unknown.
    end = time.monotonic() + 60
    bound = rows('binding') if sys.argv[1:] else []
    for site in top:
        names, path = names_of(site), str(site['path'])
        size = ''
        left = min(10, end - time.monotonic())
        if left > 0 and os.path.isdir(path):
            try:
                said = subprocess.run(['du', '-sxB1', '--apparent-size', '--', path], capture_output=True, text=True, timeout=left)
                size = said.stdout.split('\t')[0]
            except subprocess.TimeoutExpired:
                pass
        off = 'yes' if str(site['status']) == '0' else 'no'
        print('account', title(site), title(site) if names else '', '', size, off, 'yes', sep='\t')
        if sys.argv[1:]:
            for name in names + [dns(b['domain']) for b in bound if b['pid'] == site['id']]:
                print('name', title(site), name, sep='\t')
    sys.exit()

account, out, work = sys.argv[1:4]
site = next((s for s in top if title(s) == account), None)
if site is None:
    sys.exit('aaPanel has no site ' + account)
children = [s for s in sites if str(s.get('parent_id') or 0) == str(site['id'])]
ids = {site['id']} | {c['id'] for c in children}
kind = str(site.get('project_type') or 'PHP')
name, path = str(site['name']), str(site['path']).rstrip('/')

# The panel writes files for three web servers and runs the ones that are installed.
HOMES = {'nginx': '/www/server/nginx/conf', 'apache': '/www/server/apache', 'openlitespeed': '/usr/local/lsws'}
PROGRAMS = {'nginx': '/www/server/nginx/sbin/nginx', 'apache': '/www/server/apache/bin/apachectl',
            'openlitespeed': '/usr/local/lsws/bin/lswsctrl'}
live = [s for s in HOMES if os.path.exists(PROGRAMS[s])]
server = site.get('service_type') if site.get('service_type') in live else (live or ['nginx'])[0]
base = PANEL + 'vhost/' + server + '/'
found = [base + n + '.conf' for n in (kind.lower() + '_' + name, name) if os.path.isfile(base + n + '.conf')]
config = text_of(found[0]) if found else ''
served = path
if server == 'openlitespeed' and found:
    home = re.search(r'(?mi)^\s*vhRoot\s+(\S+)', config)
    served = home.group(1).rstrip('/') if home else path
    detail = base + 'detail/' + os.path.basename(found[0])
    config = text_of(detail) if os.path.isfile(detail) else ''
if str(site['status']) == '0':
    # A site that is off serves the panel's own folder, with its PHP and its rules commented out.
    config = re.sub(r'(?m)^([ \t]*)#[ \t]*(?=include\s+(?:enable-php-|' + PANEL + 'vhost/rewrite/))', r'\1', config)
    config = config.replace('/www/server/stop', path)
    served = path if served.startswith('/www/server/stop') else served

includes = {}


def follow(text, depth=0):
    for written in re.findall(r'(?mi)(?:^|[;{}])[ \t]*include(?:optional)?[ \t]+["\']?([^"\';\s]+)', text):
        if written in includes or depth > 8:
            continue
        # The panel's own request counter and its place for certificate proofs are no rules of a site.
        files = [f for f in sorted(glob.glob(os.path.join(HOMES[server], written)))
                 if os.path.basename(f) != 'site_total.conf' and '/well-known/' not in f]
        includes[written] = [t.decode(errors='replace') for t in map(named_file, files) if t is not None]
        for more in includes[written]:
            follow(more, depth + 1)


follow(config)
said = '\n'.join([config] + [t for texts in includes.values() for t in texts])


def value(pattern):
    m = re.search(r'(?mi)^\s*' + pattern + r'\s+["\']?([^"\';\n]+?)["\']?\s*;?\s*$', config)
    return m.group(1).strip() if m else ''


root = {'nginx': value('root'), 'apache': value('DocumentRoot')}.get(server, '') or served
folder = path if (root + '/').startswith(path + '/') else root.rstrip('/')
real = os.path.realpath(folder)
if not os.path.isdir(real) or real.count('/') < 2:
    sys.exit('the folder of the site is not usable: ' + folder)
if out == 'folder':
    print(real)
    sys.exit()

passwords = {}
asked = {'nginx': 'auth_basic_user_file', 'apache': 'AuthUserFile', 'openlitespeed': 'location'}[server]
for file in re.findall(r'(?mi)^\s*' + asked + r'\s+["\']?(/[^"\';\s{]+)', said):
    text = named_file(file, ('www', 'www-data', 'nobody'))
    if text is not None:
        passwords[file] = text.decode(errors='replace')
for cert, key in (('ssl_certificate', 'ssl_certificate_key'), ('SSLCertificateFile', 'SSLCertificateKeyFile'), ('certFile', 'keyFile')):
    pair = [re.search(r'(?mi)^\s*' + word + r'\s+["\']?([^"\';\s]+)', said) for word in (cert, key)]
    texts = [named_file(m.group(1)) if m else None for m in pair]
    if None not in texts:
        os.makedirs(out + '/cert', exist_ok=True)
        for text, suffix in zip(texts, ('fullchain', 'privkey')):
            with open('%s/cert/site.%s.pem' % (out, suffix), 'wb') as f:
                f.write(text)
        break

# Databases: the panel's record names the site of each; the server itself holds the rest.
binaries = ['/www/server/mysql/bin/', '/usr/bin/']
client = next((b + c for b in binaries for c in ('mariadb', 'mysql') if os.path.isfile(b + c)), '')


def login(user, password, host='', port=''):
    login.made += 1
    file = '%s/login-%d' % (work, login.made)
    quoted = lambda v: '"' + str(v).replace('\\', '\\\\').replace('"', '\\"') + '"'
    with open(os.open(file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), 'w') as f:
        f.write('[client]\nuser=%s\npassword=%s\n' % (quoted(user), quoted(password)))
        if host:
            f.write('host=%s\nport=%s\n' % (quoted(host), quoted(port or 3306)))
    return file


login.made = 0


def ask(file, query):
    return subprocess.run([client, '--defaults-extra-file=' + file, '--default-character-set=utf8mb4', '-NBr', '-e', query],
                          capture_output=True, text=True, errors='replace')


def sql(file, query):
    done = ask(file, query)
    if done.returncode:
        sys.exit('the database server refused a query: ' + done.stderr.strip()[-200:])
    return [line.split('\t') for line in done.stdout.splitlines()]


def server_of(d):
    if str(d.get('db_type') or 0) == '1':
        c = json.loads(d.get('conn_config') or '{}')
    elif d.get('sid'):
        c = next((s for s in rows('database_servers') if s['id'] == d['sid']), {})
    else:
        return ('root', rows('config')[0]['mysql_root'], '', '')
    return (c.get('db_user'), c.get('db_password'), c.get('db_host'), c.get('db_port'))


every = rows('databases')
mine = [d for d in every if d['pid'] in ids]
of_mysql = lambda d: str(d.get('type') or 'MySQL').lower() in ('mysql', 'mariadb')
grants, auth, odd, dumps, logins = [], {}, [], [], {}
for d in filter(of_mysql, mine):
    db = str(d['name'])
    if not re.fullmatch(r'[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}', db):
        odd.append(db)
        continue
    where = server_of(d)
    if where not in logins:
        logins[where] = login(*where)
    file = logins[where]
    dumps.append('%s\t%s\n' % (file, db))
    granted = "FROM mysql.user u JOIN mysql.db d ON d.User = u.User AND d.Host = u.Host WHERE REPLACE(d.Db, CHAR(92), '') = '%s'" % db
    for (show,) in sql(file, "SELECT DISTINCT CONCAT('SHOW GRANTS FOR ', QUOTE(u.User), '@', QUOTE(u.Host)) " + granted):
        grants += [line[0] + ';' for line in sql(file, show) if line[0] + ';' not in grants]
    for user, host, plugin, stored in sql(file, "SELECT DISTINCT u.User, u.Host, u.plugin, u.authentication_string " + granted):
        if plugin == 'mysql_native_password' and re.fullmatch(r'\*[0-9A-Fa-f]{40}', stored):
            kept = stored
        else:
            # MySQL's newer hash opens nothing on MariaDB. The panel keeps the password: where it
            # signs in, its hash in the form both servers know goes along, never the word itself.
            word = next((e['password'] for e in every if e['username'] == user and e.get('password')), None)
            if word is None or ask(login(user, word, where[2], where[3]), 'SELECT 1').returncode:
                continue
            kept = '*' + hashlib.sha1(hashlib.sha1(word.encode()).digest()).hexdigest().upper()
        auth.setdefault(user, {})[host] = {'auth_plugin': 'mysql_native_password', 'pass_hash': kept}
with open(work + '/dumps', 'w') as f:
    f.writelines(dumps)
known = {str(d['name']) for d in every if d['pid'] in {s['id'] for s in sites}}
loose, loose_unread = [str(d['name']) for d in every if str(d['name']) not in known], False
if client and os.path.exists('/www/server/mysql'):
    local = login('root', rows('config')[0]['mysql_root'])
    held = ask(local, "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME NOT IN ('mysql', 'information_schema', 'performance_schema', 'sys', 'test')")
    loose_unread = held.returncode != 0
    loose += [n for n in held.stdout.splitlines() if n not in known and n not in loose]


def below(p):
    return any((str(p) + '/').startswith(f + '/') for f in {folder, real, path} | {str(c['path']).rstrip('/') for c in children})


def crypted(word):
    done = subprocess.run(['openssl', 'passwd', '-6', '-stdin'], input=word + '\n', capture_output=True, text=True)
    return done.stdout.strip() if done.returncode == 0 else ''


ftp, listed = [], set()
for f in rows('ftps'):
    listed.add(f['name'])
    if f['pid'] in ids or below(f['path']):
        ftp.append({'user': f['name'], 'dir': f['path'], 'password': crypted(str(f['password'] or '')) if f['password'] else '',
                    'active': str(f['status']) == '1'})
live_ftp = '/www/server/pure-ftpd/etc/pureftpd.passwd'
if os.path.isfile(live_ftp):
    for line in text_of(live_ftp).splitlines():
        part = line.split(':')
        if len(part) > 5 and part[0] not in listed and below(part[5].replace('/./', '')):
            ftp.append({'user': part[0], 'dir': part[5].replace('/./', ''), 'password': '', 'active': True})

# Tasks: root's crontab says when each of the panel's runs, its record what it does.
spool = next((d for d in ('/var/spool/cron/crontabs', '/var/spool/cron') if os.path.isdir(d)), '')
tabs = {u: text_of(spool + '/' + u) for u in os.listdir(spool) if os.path.isfile(spool + '/' + u)} if spool else {}
own_names = names_of(site)
cron, left = [], []
names_a_site = lambda t, s: any(re.search(r'(?<![\w./-])' + re.escape(w) + r'(?![\w.-])', t) for w in [str(s['path']).rstrip('/')] + names_of(s) if w)
for task in rows('crontab'):
    said_of = str(task.get('sBody') or '').strip()
    when = next((l for l in tabs.get('root', '').splitlines() if str(task['echo']) in l and not l.lstrip().startswith('#')), None)
    if task['sType'] == 'toShell':
        # A task of another user than root is kept as that user's shell with the command below it.
        as_user = re.fullmatch(r"sudo -u \S+ bash <<'EOF'\n(.*)\nEOF", said_of, re.S)
        command = about = as_user.group(1).strip() if as_user else said_of
    elif task['sType'] == 'toUrl':
        about = str(task.get('urladdress') or '')
        command = 'curl -fsSL -m 300 -o /dev/null ' + shlex.quote(about)
        about = about.split('://')[-1].split('/')[0].split(':')[0]
    else:
        # The panel's own backups and log rotation: this server has its own of each.
        about = str(task.get('sName') or '')
        if about == name or about in [str(d['name']) for d in mine]:
            left.append(task['name'])
        continue
    if when is None or PANEL in said_of:
        # The panel's own work names no site. What does was switched off, or runs with its programs.
        if names_a_site(about, site):
            left.append(task['name'] + (' (off)' if when is None else ''))
        continue
    # Between the time and the script the panel can put a lock.
    words = when.split()
    at = words[0] if when.startswith('@') else ' '.join(words[:5])
    if names_a_site(about, site):
        if '\n' in command:
            left.append(task['name'])
        else:
            cron.append(at + ' ' + command)
    elif not any(names_a_site(about, s) for s in top):
        left.append(task['name'])
for user, tab in tabs.items():
    for line in tab.splitlines():
        if '/www/server/cron/' not in line and not line.lstrip().startswith('#') and names_a_site(line, site):
            cron.append(line.strip())

app = None
if kind.upper() not in ('PHP', 'WP', 'WP2', 'HTML'):
    c = json.loads(site.get('project_config') or '{}')
    pick = lambda *keys: next((str(c[k]) for k in keys if c.get(k)), '')
    command = pick('project_cmd', 'project_script', 'project_exe', 'project_jar', 'rfile')
    if kind == 'Node' and ' ' not in command and '.' not in command:
        command = pick('pkg_manager') + ' run ' + command
    variables = re.findall(r'(?:^|[\s{,"\'])([A-Za-z_][A-Za-z0-9_]*)\s*=', pick('project_env')) + [e['k'] for e in c.get('env_list') or [] if 'k' in e]
    app = {'kind': kind, 'command': command, 'port': pick('port'), 'version': pick('nodejs_version', 'version', 'project_jdk'),
           'variables': variables}

# Mail: the panel's mail server has its own domains, each here the mail of the site of that name.
VMAIL = '/www/vmail/'


def kept(table, file='postfixadmin.db'):
    if not os.path.isfile(VMAIL + file):
        return []
    store = sqlite3.connect('file:' + VMAIL + file + '?mode=ro', uri=True)
    store.row_factory = sqlite3.Row
    if not store.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", (table,)).fetchone():
        return []
    return [dict(r) for r in store.execute('SELECT * FROM "%s"' % table)]


def outcome(*command):
    try:
        return subprocess.run(command, capture_output=True, text=True, timeout=20).stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        return ''


on = lambda r: str(r.get('active', 1)) == '1'
at = lambda address: dns(str(address).rsplit('@', 1)[-1])
known_names = {n for s in top for n in names_of(s) + [title(s)]}
mail_domains = [dns(d['domain']) for d in kept('domain')]


def mailbox_hash(b):
    # The panel hashes with MD5-crypt, which newer mail servers refuse, and keeps the word itself
    # beside it: a word the stored hash confirms goes along in a hash both servers know.
    stored = str(b['password'] or '')
    try:
        word = base64.b64decode(binascii.unhexlify(str(b.get('password_encode') or '').strip())).decode()
    except (ValueError, UnicodeError):
        return stored
    salt = stored.split('$')[2] if stored.startswith('$1$') and stored.count('$') == 3 else ''
    if not word or '\n' in word or not salt:
        return stored
    same = subprocess.run(['openssl', 'passwd', '-1', '-salt', salt, '-stdin'], input=word + '\n', capture_output=True, text=True)
    return crypted(word) or stored if same.stdout.strip() == stored else stored


my_mail = [d for d in mail_domains if d in own_names + [account]]
boxes = [b for b in kept('mailbox') if at(b['username']) in my_mail]
mail_left = []
copies = []
try:
    with open(PANEL + 'plugin/mail_sys/forward.json') as f:
        sent = json.load(f)
except (OSError, ValueError):
    sent = {}
for way, them in sent.items():
    for c in them:
        if at(c['user']) not in my_mail or not on(c):
            continue
        if way == 'recipient' and '@' in c['user']:
            # The mailbox keeps its mail and the other address gets a copy.
            copies += [[c['user'], c['user']], [c['user'], c['forward_user']]]
        else:
            mail_left.append('%s (%s) > %s' % (c['user'], way, c['forward_user']))
mail_left += ['%s > %s' % (a['alias_domain'], a['target_domain']) for a in kept('alias_domain')
              if on(a) and my_mail and {dns(a['alias_domain']), dns(a['target_domain'])} & set(my_mail)]
relay = outcome('postconf', '-h', 'relayhost') if my_mail else ''
if relay:
    mail_left.append('relayhost ' + relay)
replies = []
for r in kept('auto_reply', 'auto_reply.db'):
    if at(r['username']) in my_mail and not os.path.isfile(str(r['content'])):
        mail_left.append('%s (automatic reply without its text)' % r['username'])
    elif at(r['username']) in my_mail:
        replies.append({'address': r['username'], 'subject': str(r['subject'] or ''), 'text': text_of(r['content']), 'active': on(r),
                        'interval': int(r['interval'] or 0), 'start': int(r['start_time'] or 0), 'end': int(r['end_time'] or 0)})
keys = {}
for d in my_mail:
    key = '/www/server/dkim/%s/default.private' % d
    if os.path.isfile(key):
        keys[d] = text_of(key)
with open(work + '/mail', 'w') as f:
    for d in my_mail:
        # Dovecot itself says where a mailbox lies; the folder can be a link to another disk.
        first = next((b for b in boxes if at(b['username']) == d and on(b)), None)
        home = outcome('doveadm', 'user', '-f', 'home', first['username']) if first else ''
        local = first['username'].rsplit('@', 1)[0] if first else ''
        lies = os.path.realpath(home[:-len(local) - 1] if local and home.endswith('/' + local) else VMAIL + d)
        if os.path.isdir(lies) and lies.count('/') > 1:
            f.write('%s\t%s\n' % (d, lies.lstrip('/')))
address = PANEL + 'data/iplist.txt'
# The panel's DNS server, BIND or PowerDNS, answers from these files.
zones = {}
for d in own_names + [account]:
    zone = '/var/named/chroot/var/named/%s.zone' % d
    if os.path.isfile(zone) and os.path.getsize(zone) <= 1 << 20:
        zones[d] = text_of(zone)
with open(out + '/aapanel.json', 'w') as f:
    json.dump({
        'name': account, 'names': own_names, 'server': server, 'config': config, 'includes': includes, 'served': served,
        'folder': folder, 'real': real, 'suspended': str(site['status']) == '0', 'app': app, 'passwords': passwords,
        'bindings': [{'name': dns(b['domain']), 'folder': str(b['path']).strip('/')} for b in rows('binding') if b['pid'] in ids],
        'children': [str(c['name']) for c in children],
        'grants': '\n'.join(grants), 'auth': auth, 'odd_databases': odd, 'loose_databases': loose,
        'postgresql': [str(d['name']) for d in mine if str(d.get('type') or '').lower() == 'pgsql'],
        'other_databases': ['%s (%s)' % (d['name'], d['type']) for d in mine if not of_mysql(d) and str(d['type']).lower() != 'pgsql'],
        'loose_unread': loose_unread, 'recorded': path if folder != path and os.path.isdir(path) and os.listdir(path) else '',
        'ftp': ftp, 'cron': '\n'.join(cron), 'tasks_left': left,
        'mailboxes': [{'address': b['username'], 'password': mailbox_hash(b) if on(b) else '', 'quota': int(b['quota'] or 0), 'active': on(b)} for b in boxes],
        'forwards': [[a['address'], to] for a in kept('alias') if at(a['address']) in my_mail and on(a) for to in re.split(r'[,\s]+', str(a['goto'])) if to] + copies,
        'replies': replies, 'dkim': keys, 'zones': zones, 'mail_left': mail_left, 'loose_mail': [d for d in mail_domains if d not in known_names],
        'addresses': text_of(address).split() if os.path.isfile(address) else [],
    }, f)
with open(work + '/folder', 'w') as f:
    f.write(real.lstrip('/'))
