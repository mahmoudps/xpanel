# Describes one site of aaPanel, or with no account lists them all, with `domains` each of their names
# as well, with `names` the accounts' names alone: the panel's records, what the site's web server really serves, its databases, logins and
# tasks. Runs on the source with the panel's own Python, which holds nothing but the standard
# library here.
import base64, binascii, glob, hashlib, json, os, re, shlex, sqlite3, subprocess, sys, time

@NAMED_FILE@

PANEL = '/www/server/panel/'
# A newer panel keeps a table in a file of its own; an older one has them all in `default.db`.
stores = []
for file in sorted(glob.glob(PANEL + 'data/db/*.db')) + glob.glob(PANEL + 'data/docker.db') + [PANEL + 'data/default.db']:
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


def port_of(d):
    # The port of the web itself is none that a visitor writes.
    port = str(d.get('port') or 80)
    return '' if port in ('80', '443') else port


# One name can open two sites, each at a port of its own: it belongs to the one it opens without a port.
owners = {}
for d in sorted(domains, key=lambda d: (port_of(d) != '', d['id'])):
    owners.setdefault(dns(d['name']), d['pid'])


def names_of(site):
    return list(dict.fromkeys(dns(d['name']) for d in domains if d['pid'] == site['id'] and owners[dns(d['name'])] == site['id']))


def is_domain(name):
    return len(name) < 254 and re.fullmatch(r'(?:[a-z0-9_](?:[a-z0-9_-]{0,61}[a-z0-9])?\.)+(?!\d+$)[a-z0-9-]{2,63}', name) is not None


def title_of(site):
    # A project of another language is named by hand: its first domain names the account.
    name, names = dns(site['name']), [n for n in names_of(site) if is_domain(n)]
    name = name if name in names or not names else names[0]
    bare = name[4:] if name.startswith('www.') else ''
    # Here a site answers at `www.` by itself. The bare name can be its mail domain.
    name = bare if '.' in bare and bare not in owners else name
    if is_domain(name) and owners.get(name, site['id']) == site['id']:
        return name
    # An account has a domain. A site that is reached by an address or a port alone gets a made-up one.
    return (re.sub('[^a-z0-9]+', '-', dns(site['name'])).strip('-')[:40].strip('-') or 'site') + MADE_UP


MADE_UP = '.internal'
titles = {}
for s in top:
    t = title_of(s)
    titles[s['id']] = t if t not in titles.values() else '%s-%s%s' % (t.replace(MADE_UP, ''), s['id'], MADE_UP)


def title(site):
    return titles[site['id']]


# Mail: the panel's mail server has its own domains, each here the mail of the site of that name.
VMAIL = '/www/vmail/'


def mail_rows(table, file='postfixadmin.db'):
    if not os.path.isfile(VMAIL + file):
        return []
    store = sqlite3.connect('file:' + VMAIL + file + '?mode=ro', uri=True)
    store.row_factory = sqlite3.Row
    if not store.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", (table,)).fetchone():
        return []
    return [dict(r) for r in store.execute('SELECT * FROM "%s"' % table)]


on = lambda r: str(r.get('active', 1)) == '1'
domain_of = lambda address: dns(str(address).rsplit('@', 1)[-1])
bindings = rows('binding')


def mail_names(site):
    return names_of(site) + [title(site)] + [dns(b['domain']) for b in bindings if b['pid'] == site['id']]


mail_domains = [dns(d['domain']) for d in mail_rows('domain')]
# One that no site has a name of is an account too, with its mail and an empty website.
used = {domain_of(b['username']) for b in mail_rows('mailbox')} | {domain_of(a['address']) for a in mail_rows('alias')}
lone = used & set(mail_domains) - {n for s in top for n in mail_names(s)}
for d in sorted(filter(is_domain, lone)):
    alone = {'id': 'mail ' + d, 'name': d, 'path': VMAIL + d, 'status': '1', 'mail_only': True}
    domains.append({'id': 0, 'pid': alone['id'], 'name': d, 'port': 80})
    owners[d], titles[alone['id']] = alone['id'], d
    top.append(alone)

if sys.argv[1:] == ['names']:
    for name in titles.values():
        print(name)
    sys.exit()
if sys.argv[1:] in ([], ['domains']):
    # The list is waited for: a size that is not known by then stays unknown.
    end = time.monotonic() + 60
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
        print('account', title(site), title(site), '', size, off, sep='\t')
        if sys.argv[1:]:
            for name in names + [dns(b['domain']) for b in bindings if b['pid'] == site['id']]:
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
in_place = sys.argv[4:] == ['1']
if site.get('mail_only') and out != 'folder' and not in_place:
    # Its mail comes along as that of any site does, and its home is empty.
    path = work + '/empty'
    os.mkdir(path)

# The panel writes files for three web servers and runs the ones that are installed.
HOMES = {'nginx': '/www/server/nginx/conf', 'apache': '/www/server/apache', 'openlitespeed': '/usr/local/lsws'}
PROGRAMS = {'nginx': '/www/server/nginx/sbin/nginx', 'apache': '/www/server/apache/bin/apachectl',
            'openlitespeed': '/usr/local/lsws/bin/lswsctrl'}
MAIN = {'nginx': '/www/server/nginx/conf/nginx.conf', 'apache': '/www/server/apache/conf/httpd.conf'}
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
    # A site that is off serves the panel's own folder, with every file it includes commented out.
    config = re.sub(r'(?m)^([ \t]*)#[ \t]*(?=(?:include|IncludeOptional)\s)', r'\1', config)
    config = config.replace('/www/server/stop', path)
    served = path if served.startswith('/www/server/stop') else served

includes = {}


INCLUDE = re.compile(r'(?mi)(?:^|[;{}])[ \t]*include(?:optional)?[ \t]+["\']?([^"\';\s]+)')


def follow(text, depth=0):
    for written in INCLUDE.findall(text):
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

# What stands outside every site counts for each of them: the web server's own file with those it includes, such as
# one that an administrator laid beside the files of the sites. Those of other sites and the panel's own say nothing.
OF_PANEL = re.compile(r'(?:(?:0\.)?default|0\.(?:site_total_\w+|websocket|fastcgi_cache|monitor_log_format|adminer)|phpfpm_status|phpinfo'
                      r'|phpmyadmin|(?:bt|free_)?waf|waf2monitor_data|total|limit|tmp_apply_ip_ssl|java_.*_upstream)\.conf')
of_sites = {p + str(s['name']) + '.conf' for s in sites for p in ('', str(s.get('project_type') or 'PHP').lower() + '_')}
server_files = []


def outside(text):
    """The text without its `server` blocks and `VirtualHost` sections: what those include counts for them alone."""
    text = re.sub(r'(?m)^[ \t]*#.*$', '', text)
    text = re.sub(r'(?is)<VirtualHost\b.*?</VirtualHost\s*>', '', text)
    kept = ''
    while True:
        block = re.search(r'(?<![\w$.-])server\s*\{', text)
        if not block:
            return kept + text
        kept, end, depth = kept + text[:block.start()], block.end(), 1
        while depth and end < len(text):
            depth += {'{': 1, '}': -1}.get(text[end], 0)
            end += 1
        text = text[end:]


def gather(file, depth=0):
    name = os.path.basename(file)
    if depth > 8 or name in of_sites or OF_PANEL.fullmatch(name) or file in [f for f, _ in server_files]:
        return
    text = named_file(file)
    if text is None:
        return
    text = text.decode(errors='replace')
    server_files.append((file, text))
    for written in INCLUDE.findall(outside(text)):
        for more in sorted(glob.glob(os.path.join(HOMES[server], written))):
            gather(more, depth + 1)


# One pool of a PHP version runs the pages of all its sites.
php_pools = {}
if server in MAIN:
    gather(MAIN[server])
    for version in glob.glob('/www/server/php/[0-9][0-9]'):
        text = (named_file(version + '/etc/php-fpm.conf') or b'').decode(errors='replace')
        php_pools['.'.join(version[-2:])] = dict(
            re.findall(r'(?m)^[ \t]*(pm\.max_children|request_terminate_timeout)[ \t]*=[ \t]*"?(\w+)', text))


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
# The panel records a database with one site. Another site uses it too when a settings file of its own
# holds the user and the password of that record.
SETTINGS = ('wp-config.php', '.env', 'configuration.php')


def settings_in(top):
    texts = []
    for at, folders, files in os.walk(top):
        deepest = at[len(top):].count('/') > 1
        folders[:] = [] if deepest else [f for f in folders if f not in ('node_modules', 'vendor')]
        texts += [named_file(at + '/' + f) for f in files if f in SETTINGS]
    return [t.decode(errors='replace') for t in texts if t is not None]


def signs_in(text, d):
    words = [str(d.get(k) or '') for k in ('name', 'username', 'password')]
    return all(w and re.search(r'(?<![\w-])' + re.escape(w) + r'(?![\w-])', text) for w in words)


others = [d for d in every if of_mysql(d) and d['pid'] in {s['id'] for s in sites} - ids]
settings = settings_in(real) if others else []
shared = [d for d in others if any(signs_in(t, d) for t in settings)]
grants, auth, odd, dumps, logins = [], {}, [], [], {}
for d in list(filter(of_mysql, mine)) + shared:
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
cron, cron_own, left = [], [], []
written_in = lambda word, text: bool(word) and re.search(r'(?<![\w./-])' + re.escape(word) + r'(?![\w.-])', text) is not None


def site_named(text):
    # The folder of one site can lie inside another's: the innermost one is meant.
    inside = [s for s in top if written_in(str(s['path']).rstrip('/'), text)]
    if inside:
        return max(inside, key=lambda s: len(str(s['path']).rstrip('/')))['id']
    return next((s['id'] for s in top if any(written_in(n, text) for n in names_of(s))), None)


def host_of(url):
    return str(url or '').split('://')[-1].split('/')[0].split(':')[0]


# What the panel does for its own server: this one has its own of each.
CARE = ('logs', 'special_log', 'log_cleanup', 'rememory', 'sync_time', 'webshell')
for task in rows('crontab'):
    said_of = str(task.get('sBody') or '').strip()
    when = next((l for l in tabs.get('root', '').splitlines() if str(task['echo']) in l and not l.lstrip().startswith('#')), None)
    if task['sType'] == 'toShell':
        # A task of a chosen user is kept as that user's shell with the command below it, by older versions behind it.
        as_user = re.fullmatch(r"sudo -u \S+ bash (?:<<'EOF'\n(.*)\nEOF|-c '([^']*)')", said_of, re.S)
        command = about = (as_user.group(1) or as_user.group(2) or '').strip() if as_user else said_of
    elif task['sType'] == 'toUrl':
        about = str(task.get('urladdress') or '')
        command = 'curl -fsSL -m 300 -o /dev/null ' + shlex.quote(about)
        about = host_of(about)
    else:
        # A backup, a restart or a request that sends data, of one site or database, of a folder, or of all.
        kind_of, about = str(task['sType']), str(task.get('sName') or '')
        if kind_of == 'to_post':
            about = host_of(task.get('urladdress'))
        if kind_of == 'database':
            its = about in [str(d['name']) for d in mine]
        else:
            its = (next((s['id'] for s in top if str(s['name']) == about), None) or site_named(about)) in (site['id'], None)
        if kind_of not in CARE and (its or about in ('', 'ALL')):
            left.append(task['name'])
        continue
    if when is None or PANEL in said_of:
        # The panel's own work names no site. What does was switched off, or runs with its programs.
        if site_named(about) == site['id']:
            left.append(task['name'] + (' (off)' if when is None else ''))
        continue
    # Between the time and the script the panel can put a lock.
    words = when.split()
    at = words[0] if when.startswith('@') else ' '.join(words[:5])
    if site_named(about) == site['id']:
        if '\n' in command:
            left.append(task['name'])
        else:
            # The panel's tasks are scripts, where a % is a letter like any other; in a crontab it is not.
            cron.append(at + ' ' + command.replace('%', r'\%'))
    elif site_named(about) is None:
        left.append(task['name'])
for user, tab in tabs.items():
    for line in tab.splitlines():
        if '/www/server/cron/' not in line and not line.lstrip().startswith('#') and site_named(line) == site['id']:
            cron.append(line.strip())
            cron_own.append(line.strip())

app = None
if kind.upper() not in ('PHP', 'WP', 'WP2', 'HTML'):
    c = json.loads(site.get('project_config') or '{}')
    pick = lambda *keys: next((str(c[k]) for k in keys if c.get(k)), '')
    command = pick('project_cmd', 'project_script', 'project_exe', 'project_jar', 'rfile')
    if kind == 'Node':
        # A script of its package.json, a file, or a command.
        try:
            # The customer's own file: no link is followed and no pipe is waited for.
            with open(os.open(folder + '/package.json', os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)) as f:
                scripts = json.loads(f.read(1 << 20)).get('scripts')
        except (OSError, ValueError, AttributeError):
            scripts = None
        if isinstance(scripts, dict) and command in scripts:
            command = str(scripts[command])
        elif os.path.isfile(os.path.join(folder, command)):
            command = 'node ' + command
    elif kind == 'Python' and not c.get('project_cmd') and command:
        if pick('stype') == 'python':
            command = 'python3 ' + command
        else:
            # The panel starts it through a server by the module's name.
            lies = os.path.relpath(os.path.join(folder, command), folder)
            module = re.sub(r'\.py$', '', lies).replace('/', '.')
            command = '%s %s:%s' % ('uvicorn' if pick('xsgi') == 'asgi' else 'gunicorn', module, pick('call_app') or 'app')
    variables = {k: v.strip('"\'') for k, v in re.findall(r'(?:^|[\s{,"\'])([A-Za-z_][A-Za-z0-9_]*)\s*=\s*("[^"]*"|\'[^\']*\'|[^\s,}]*)', pick('project_env'))}
    variables.update((str(e['k']), str(e.get('v') or '')) for e in c.get('env_list') or [] if 'k' in e)
    app = {'kind': kind, 'command': command, 'port': pick('port'), 'version': pick('nodejs_version', 'version', 'project_jdk'),
           'variables': variables}

def outcome(*command):
    try:
        return subprocess.run(command, capture_output=True, text=True, timeout=20).stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        return ''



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


my_mail = [d for d in mail_domains if d in mail_names(site)]
boxes = [b for b in mail_rows('mailbox') if domain_of(b['username']) in my_mail]
mail_left = []
copies = []
try:
    with open(PANEL + 'plugin/mail_sys/forward.json') as f:
        sent = json.load(f)
except (OSError, ValueError):
    sent = {}
for way, them in sent.items():
    for c in them:
        if domain_of(c['user']) not in my_mail or not on(c):
            continue
        if way == 'recipient' and '@' in c['user']:
            # The mailbox keeps its mail and the other address gets a copy.
            copies += [[c['user'], c['user']], [c['user'], c['forward_user']]]
        else:
            mail_left.append('%s (%s) > %s' % (c['user'], way, c['forward_user']))
mail_left += ['%s > %s' % (a['alias_domain'], a['target_domain']) for a in mail_rows('alias_domain')
              if on(a) and my_mail and {dns(a['alias_domain']), dns(a['target_domain'])} & set(my_mail)]
relay = outcome('postconf', '-h', 'relayhost') if my_mail else ''
if relay:
    mail_left.append('relayhost ' + relay)
replies = []
for r in mail_rows('auto_reply', 'auto_reply.db'):
    if domain_of(r['username']) in my_mail and not os.path.isfile(str(r['content'])):
        mail_left.append('%s (automatic reply without its text)' % r['username'])
    elif domain_of(r['username']) in my_mail:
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
        first = next((b for b in boxes if domain_of(b['username']) == d and on(b)), None)
        home = outcome('doveadm', 'user', '-f', 'home', first['username']) if first else ''
        local = first['username'].rsplit('@', 1)[0] if first else ''
        lies = os.path.realpath(home[:-len(local) - 1] if local and home.endswith('/' + local) else VMAIL + d)
        if os.path.isdir(lies) and lies.count('/') > 1:
            f.write('%s\t%s\n' % (d, lies.lstrip('/')))
# The panel's Docker page has a list of sites of its own.
docker_sites = sorted({dns(d['name']) for d in rows('dk_sites')} - {dns(s['name']) for s in sites})
# The address the panel asked the internet for, and the ones the server has.
address = PANEL + 'data/iplist.txt'
addresses = text_of(address).split() if os.path.isfile(address) else []
addresses += [a for a in outcome('hostname', '-I').split() if a not in addresses]
# The panel's DNS server, BIND or PowerDNS, answers from these files.
zones = {}
for d in own_names + [account]:
    zone = '/var/named/chroot/var/named/%s.zone' % d
    if os.path.isfile(zone) and os.path.getsize(zone) <= 1 << 20:
        zones[d] = text_of(zone)
def firewall():
    """What the panel's firewall, a module of its web server, refuses of this site by rules it was not installed with."""
    kept = next((f for s in live for f in ('free_waf', 'btwaf') if os.path.isfile('%svhost/%s/%s.conf' % (PANEL, s, f))), None)
    if kept is None or site.get('mail_only'):
        return None
    folder, rules, limits = '/www/server/' + kept, [], []

    def held(file, kind=list):
        whole = '%s/%s.json' % (folder, file)
        try:
            got = json.loads((named_file(whole) or b'').decode())
        except (ValueError, RecursionError):
            got = None
        if isinstance(got, kind):
            return got
        if os.path.exists(whole):
            rules.append(file + ' (?)')
        return kind()

    config, by_site = held('config', dict), held('site', dict)
    names = [str(s['name']) for s in [site] + children]
    # A site that the firewall has no entry of is under the rules of the whole server.
    mine = [e for e in (by_site.get(n, {}) for n in names) if isinstance(e, dict) and e.get('open', True)]
    if not config.get('open', True) or not mine:
        return None

    def number(end):
        # An address is a text, a number or its four parts.
        if isinstance(end, int):
            end = [end >> bits & 255 for bits in (24, 16, 8, 0)]
        return '.'.join(map(str, end)) if isinstance(end, list) else str(end)

    listed = [e[:2] for e in held('rule/ip_black') if isinstance(e, list)] + [e[:1] for e in held('rule/ip_black_v6') if isinstance(e, list)]
    addresses = ['-'.join(dict.fromkeys(map(number, e))) for e in listed]

    def named(rule, found):
        if found:
            rules.append('%s (%d)' % (rule, found))

    part = lambda holder, key: holder[key] if isinstance(holder.get(key), dict) else {}
    size = lambda v, usual=(): sum(e not in usual for e in v) if isinstance(v, (list, dict)) else 0
    for file in ('url_black', 'url_request_mode'):
        named(file, size(held('rule/' + file)))
    for file in ('reg_tions', 'reg_city'):
        named(file, sum(any(n in part(r, 'site') for n in ['allsite'] + names) for r in held('rule/' + file) if isinstance(r, dict)))
    for key in ('ua_black', 'uri_find', 'body_character_string', 'url_cc_param'):
        named(key, size(config.get(key)))
    # The first two are written with every site the panel makes.
    for key, usual in (('disable_php_path', ('^/images/', '^/js/', '^/css/', '^/upload/', '^/static/')), ('disable_upload_ext', ('php', 'jsp')),
                       ('disable_path', ()), ('disable_ext', ()), ('url_rule', ()), ('url_tell', ())):
        named(key, sum(size(e.get(key), usual) for e in mine))
    for key in ('drop_abroad', 'drop_china'):
        named(key, part(config, key).get('open') is True and sum(e.get(key) is True for e in mine))
    # Requests in so many seconds. Each site has a limit: one that is not the server's was chosen for it.
    usual = part(config, 'cc')
    if usual.get('open'):
        limits = ['%s/%s' % (c.get('limit'), c.get('cycle')) for c in (part(e, 'cc') for e in mine)
                  if c.get('open') and any(c.get(k) != usual.get(k) for k in ('limit', 'cycle', 'endtime'))]
    limits += ['%s %s/%s' % (url, c.get('frequency'), c.get('cycle')) for url, c in part(config, 'cc_uri_frequency').items() if isinstance(c, dict)]
    return {'folder': folder, 'blocked': len(addresses), 'addresses': [a for a in addresses if re.fullmatch(r'[0-9A-Fa-f:./-]{2,90}', a)][:50],
            'rules': rules, 'limits': limits[:50]}


# Pages that nginx keeps for a while, in a folder of the site: nginx itself deletes whatever else lies there.
stored = [os.path.realpath(p) for p in re.findall(r'(?mi)^\s*\w+_cache_path\s+["\']?(/[^"\';\s]+)', said)]
with open(work + '/excluded', 'w') as f:
    f.writelines(p.lstrip('/') + '\n' for p in stored if p.startswith(real + '/'))
with open(out + '/aapanel.json', 'w') as f:
    json.dump({
        'name': account, 'recorded_name': name, 'names': own_names, 'server': server, 'config': config, 'includes': includes, 'server_files': server_files, 'php_pools': php_pools, 'served': served,
        'folder': folder, 'real': real, 'suspended': str(site['status']) == '0', 'app': app, 'passwords': passwords,
        'bindings': [{'name': dns(b['domain']), 'folder': str(b['path']).strip('/')} for b in bindings if b['pid'] in ids],
        'children': [str(c['name']) for c in children], 'docker_sites': docker_sites,
        'ports': ['%s:%s' % (dns(d['name']), port_of(d)) for d in domains if d['pid'] == site['id'] and port_of(d)],
        'ends': str(site.get('edate') or '') if re.fullmatch(r'[1-9]\d{3}-\d\d-\d\d', str(site.get('edate') or '')) else '',
        'grants': '\n'.join(grants), 'auth': auth, 'odd_databases': odd, 'loose_databases': loose,
        'shared_databases': [str(d['name']) for d in shared if str(d['name']) not in odd],
        'postgresql': [str(d['name']) for d in mine if str(d.get('type') or '').lower() == 'pgsql'],
        'other_databases': ['%s (%s)' % (d['name'], d['type']) for d in mine if not of_mysql(d) and str(d['type']).lower() != 'pgsql'],
        'loose_unread': loose_unread, 'recorded': path if folder != path and os.path.isdir(path) and os.listdir(path) else '',
        'ftp': ftp, 'cron': '\n'.join(cron), 'cron_own': cron_own, 'tasks_left': left,
        'mailboxes': [{'address': b['username'], 'password': mailbox_hash(b) if on(b) else '', 'quota': int(b['quota'] or 0), 'active': on(b)} for b in boxes],
        'forwards': [[a['address'], to] for a in mail_rows('alias') if domain_of(a['address']) in my_mail and on(a) for to in re.split(r'[,\s]+', str(a['goto'])) if to] + copies,
        'mail_server': os.path.isfile(VMAIL + 'postfixadmin.db'), 'replies': replies, 'dkim': keys, 'zones': zones, 'mail_left': mail_left, 'mail_only': 'mail_only' in site,
        'mail_domains': [dns(d['domain']) for d in mail_rows('domain') if on(d) and dns(d['domain']) in my_mail],
        'addresses': addresses, 'firewall': firewall(),
    }, f)
with open(work + '/folder', 'w') as f:
    f.write(real.lstrip('/'))
