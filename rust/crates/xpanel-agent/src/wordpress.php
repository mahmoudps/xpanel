<?php
// Runs inside a WordPress of the account through WP-CLI. The agent puts `$in` and `$mark` before it and reads the one
// answer between the marks: plugins print what they like.
$answer = function ($value) use ($mark) {
    echo "\n@@$mark" . json_encode($value, JSON_INVALID_UTF8_SUBSTITUTE | JSON_UNESCAPED_SLASHES) . "@@$mark\n";
    exit(0);
};
$refuse = fn (string $why) => $answer(['refused' => $why]);
$administrators = fn () => get_users(['role' => 'administrator', 'orderby' => 'ID', 'fields' => ['ID', 'user_login'], 'number' => 200]);
$person = function () use ($in, $refuse) {
    $user = get_user_by('id', (int) $in['id']);
    return $user && $user->ID > 0 ? $user : $refuse('no_user');
};
// The site keeps one administrator, or nobody could manage it from inside.
$keep_one = function ($user) use ($administrators, $refuse) {
    $all = $administrators();
    if (count($all) === 1 && (int) $all[0]->ID === (int) $user->ID) {
        $refuse('last_administrator');
    }
};

switch ($in['op']) {
    case 'look':
        global $wpdb;
        require_once ABSPATH . 'wp-admin/includes/admin.php';
        if ($in['refresh']) {
            wp_version_check([], true);
            wp_update_plugins();
            wp_update_themes();
        }
        $plugins = [];
        $newer = get_site_transient('update_plugins');
        $by_itself = (array) get_site_option('auto_update_plugins', []);
        foreach (get_plugins() as $file => $one) {
            $next = $newer->response[$file] ?? null;
            $plugins[] = [
                'slug' => dirname($file) === '.' ? basename($file, '.php') : dirname($file),
                'name' => html_entity_decode(wp_strip_all_tags($one['Name'])),
                'version' => (string) $one['Version'],
                'active' => is_plugin_active($file),
                'newVersion' => $next->new_version ?? null,
                'autoUpdate' => in_array($file, $by_itself, true),
            ];
        }
        $themes = [];
        $newer = get_site_transient('update_themes');
        $by_itself = (array) get_site_option('auto_update_themes', []);
        $current = [get_stylesheet(), get_template()];
        foreach (wp_get_themes(['errors' => null]) as $slug => $one) {
            $themes[] = [
                'slug' => (string) $slug,
                'name' => html_entity_decode(wp_strip_all_tags((string) $one->get('Name'))),
                'version' => (string) $one->get('Version'),
                'active' => $slug === $current[0],
                'parent' => $current[0] !== $current[1] && $slug === $current[1],
                'newVersion' => $newer->response[$slug]['new_version'] ?? null,
                'autoUpdate' => in_array($slug, $by_itself, true),
            ];
        }
        $users = [];
        foreach (get_users(['orderby' => 'ID', 'number' => 200]) as $one) {
            $users[] = [
                'id' => (int) $one->ID,
                'login' => $one->user_login,
                'name' => $one->display_name,
                'email' => $one->user_email,
                'roles' => array_values($one->roles),
                'createdAt' => mysql2date('Y-m-d\TH:i:s\Z', $one->user_registered, false),
            ];
        }
        $core = null;
        $checked = get_site_transient('update_core');
        foreach ($checked->updates ?? [] as $offer) {
            if (($offer->response ?? '') === 'upgrade' && ($core === null || version_compare($offer->current, $core, '>'))) {
                $core = $offer->current;
            }
        }
        $late = 0;
        foreach (_get_cron_array() ?: [] as $at => $hooks) {
            $late += $at < time() - 3600 ? count($hooks) : 0;
        }
        $loaded = "'yes', 'on', 'auto-on', 'auto'";
        $answer([
            'version' => $GLOBALS['wp_version'],
            'newVersion' => $core,
            'checkedAt' => empty($checked->last_checked) ? null : gmdate('Y-m-d\TH:i:s\Z', $checked->last_checked),
            'title' => html_entity_decode(get_option('blogname'), ENT_QUOTES),
            'homeUrl' => home_url('/'),
            'adminUrl' => admin_url(),
            'multisite' => is_multisite(),
            'plugins' => $plugins,
            'themes' => $themes,
            'users' => $users,
            'userCount' => (int) $wpdb->get_var("SELECT COUNT(*) FROM $wpdb->users"),
            'roles' => array_keys(wp_roles()->roles),
            'defaultRole' => (string) get_option('default_role'),
            'database' => DB_NAME,
            'pluginFolder' => WP_PLUGIN_DIR,
            'contentFolder' => WP_CONTENT_DIR,
            'pageCache' => file_exists(WPMU_PLUGIN_DIR . '/xpanel-page-cache.php'),
            // Whose program keeps the object cache, when one does.
            'objectCache' => file_exists(WP_CONTENT_DIR . '/object-cache.php')
                ? (get_plugin_data(WP_CONTENT_DIR . '/object-cache.php', false, false)['Name'] ?: 'object-cache.php')
                : null,
            'health' => [
                'php' => PHP_VERSION,
                'databaseServer' => (string) $wpdb->get_var('SELECT VERSION()'),
                'databaseBytes' => (int) $wpdb->get_var('SELECT SUM(data_length + index_length) FROM information_schema.tables WHERE table_schema = DATABASE()'),
                'loadedOptionsBytes' => (int) $wpdb->get_var("SELECT SUM(LENGTH(option_value)) FROM $wpdb->options WHERE autoload IN ($loaded)"),
                'https' => strpos(home_url(), 'https://') === 0,
                'debugShown' => WP_DEBUG && WP_DEBUG_DISPLAY,
                'searchHidden' => !get_option('blog_public'),
                'lateTasks' => $late,
            ],
        ]);

    case 'session':
        // Sets the cookies of a person's session, as wp_set_auth_cookie() would send them, and nothing else: no plugin
        // is told of a sign-in with a password, because there was none.
        $user = $in['login'] === null ? ($administrators()[0] ?? null) : get_user_by('login', $in['login']);
        // Without this WordPress makes cookies for the user 0, who does not exist.
        if (!$user || (int) $user->ID < 1) {
            $refuse('no_user');
        }
        $_SERVER['REMOTE_ADDR'] = $in['address'];
        $_SERVER['HTTP_USER_AGENT'] = $in['browser'];
        $values = [];
        add_action('set_auth_cookie', function ($value) use (&$values) { $values['auth'] = $value; }, PHP_INT_MAX);
        add_action('set_logged_in_cookie', function ($value) use (&$values) { $values['logged_in'] = $value; }, PHP_INT_MAX);
        add_filter('send_auth_cookies', '__return_false', PHP_INT_MAX);
        $secure = (bool) $in['secure'];
        wp_set_auth_cookie($user->ID, false, $secure);
        if (empty($values['auth']) || empty($values['logged_in'])) {
            $refuse('no_session');
        }
        $name = $secure ? SECURE_AUTH_COOKIE : AUTH_COOKIE;
        $home_secure = $secure && parse_url(get_option('home'), PHP_URL_SCHEME) === 'https';
        $cookies = [
            [$name, $values['auth'], PLUGINS_COOKIE_PATH, $secure],
            [$name, $values['auth'], ADMIN_COOKIE_PATH, $secure],
            [LOGGED_IN_COOKIE, $values['logged_in'], COOKIEPATH, $home_secure],
        ];
        if (COOKIEPATH !== SITECOOKIEPATH) {
            $cookies[] = [LOGGED_IN_COOKIE, $values['logged_in'], SITECOOKIEPATH, $home_secure];
        }
        $answer([
            'login' => $user->user_login,
            'domain' => (string) COOKIE_DOMAIN,
            'to' => admin_url(),
            'cookies' => array_map(fn ($c) => ['name' => $c[0], 'value' => $c[1], 'path' => $c[2], 'secure' => $c[3]], $cookies),
        ]);

    case 'person':
        // Whom a sign-in would open for, and where.
        $user = $in['login'] === null ? ($administrators()[0] ?? null) : get_user_by('login', $in['login']);
        $user && (int) $user->ID > 0 ? $answer(['login' => $user->user_login, 'to' => admin_url()]) : $refuse('no_user');

    case 'page-cache':
        // WordPress loads what lies in this folder by itself; nobody can switch it off from its dashboard.
        $file = WPMU_PLUGIN_DIR . '/xpanel-page-cache.php';
        if ($in['code'] === null) {
            !file_exists($file) || unlink($file) ? $answer(['done' => true]) : $refuse('not_written');
        }
        $new = "$file.new";
        wp_mkdir_p(WPMU_PLUGIN_DIR) && file_put_contents($new, $in['code']) === strlen($in['code']) && rename($new, $file)
            ? $answer(['done' => true]) : $refuse('not_written');

    case 'copied':
        wp_cache_flush();
        $in['shown'] === null || update_option('blog_public', $in['shown']);
        $answer(['done' => true]);

    case 'shown':
        $answer(['shown' => (string) get_option('blog_public')]);

    case 'object-cache-off':
        require_once ABSPATH . 'wp-admin/includes/plugin.php';
        $file = WP_CONTENT_DIR . '/object-cache.php';
        // Only the file of the plugin the panel put in; another one is the site's own.
        if (file_exists($file) && get_plugin_data($file, false, false)['Name'] === $in['name'] && !unlink($file)) {
            $refuse('not_written');
        }
        $answer(['installed' => is_plugin_active('redis-cache/redis-cache.php')]);

    case 'user-create':
        $id = wp_insert_user([
            'user_login' => $in['login'], 'user_email' => $in['email'], 'user_pass' => $in['password'], 'role' => $in['role'],
        ]);
        is_wp_error($id) ? $answer(['said' => wp_strip_all_tags($id->get_error_message())]) : $answer(['id' => $id]);

    case 'user-password':
        $user = $person();
        wp_set_password($in['password'], $user->ID);
        WP_Session_Tokens::get_instance($user->ID)->destroy_all();
        $answer(['login' => $user->user_login]);

    case 'user-role':
        $user = $person();
        if (!get_role($in['role'])) {
            $refuse('no_role');
        }
        if ($in['role'] !== 'administrator') {
            $keep_one($user);
        }
        $user->set_role($in['role']);
        $answer(['login' => $user->user_login]);

    case 'user-delete':
        require_once ABSPATH . 'wp-admin/includes/admin.php';
        $user = $person();
        $keep_one($user);
        $heir = get_user_by('id', (int) $in['contentTo']);
        if (!$heir || (int) $heir->ID === (int) $user->ID) {
            $refuse('no_user');
        }
        wp_delete_user($user->ID, $heir->ID) ? $answer(['login' => $user->user_login]) : $refuse('not_deleted');
}
$refuse('unknown');
