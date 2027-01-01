<?php
/**
 * Plugin Name: Page cache of the server
 * Description: Lets the server keep the public pages ready for visitors, and tells it which pages changed, so that they see a change at once. The panel put this file here; switch it off there.
 * Version: 1.0.0
 * License: AGPL-3.0-only
 */

defined('ABSPATH') || exit;

(static function () {
    $links = [];
    $everything = false;

    // Every page a public post shows on: its own, the lists it is in, and their feeds.
    $collect = static function ($id) use (&$links) {
        $post = get_post($id);
        if (!$post || $post->post_status !== 'publish' || !is_post_type_viewable($post->post_type)) {
            return;
        }
        $found = [
            get_permalink($post),
            home_url('/'),
            get_post_type_archive_link($post->post_type),
            get_author_posts_url($post->post_author),
            get_feed_link(),
            get_post_comments_feed_link($post->ID),
            home_url('/wp-sitemap.xml'),
        ];
        if ($post->post_type === 'post') {
            [$year, $month, $day] = explode('-', substr($post->post_date, 0, 10));
            array_push($found, get_year_link($year), get_month_link($year, $month), get_day_link($year, $month, $day));
        }
        foreach (get_object_taxonomies($post->post_type) as $taxonomy) {
            if (!is_taxonomy_viewable($taxonomy)) {
                continue;
            }
            foreach (get_the_terms($post, $taxonomy) ?: [] as $term) {
                if ($term instanceof WP_Term) {
                    array_push($found, get_term_link($term), get_term_feed_link($term->term_id, $taxonomy));
                }
            }
        }
        foreach ($found as $link) {
            if (is_string($link) && $link !== '') {
                $links[$link] = true;
            }
        }
    };
    $all = static function () use (&$everything) {
        $everything = true;
    };

    // Before a change, for the address or the list it leaves; and after it. WordPress and shops call the second one for
    // every change of a post, of its comments and of its stock.
    add_action('pre_post_update', $collect);
    add_action('wp_trash_post', $collect);
    add_action('before_delete_post', $collect);
    add_action('clean_post_cache', $collect);
    // What stands on every page.
    foreach (['switch_theme', 'customize_save_after', 'wp_update_nav_menu', 'permalink_structure_changed',
        'update_option_sidebars_widgets', 'update_option_blogname', 'update_option_blogdescription',
        'activated_plugin', 'deactivated_plugin', 'upgrader_process_complete'] as $change) {
        add_action($change, $all);
    }

    // The server keeps an answer only for visitors without a cookie, and only when the site allows it. A page with an
    // address of its own is kept for ten minutes; what WordPress or a plugin keeps out of caches stays out.
    add_action('template_redirect', static function () {
        if (is_user_logged_in() || is_404() || is_search() || is_preview() || post_password_required()
            || ($_SERVER['QUERY_STRING'] ?? '') !== '' || !in_array($_SERVER['REQUEST_METHOD'] ?? '', ['GET', 'HEAD'], true)) {
            return;
        }
        // Decided once the page is whole, so that one which broke off half-way is never kept.
        ob_start();
        header_register_callback(static function () {
            $said = preg_grep('/^(cache-control|expires|pragma|set-cookie|x-accel-expires):/i', headers_list());
            if (!$said && http_response_code() === 200 && !defined('DONOTCACHEPAGE')) {
                header('X-Accel-Expires: 600');
            }
        });
    }, PHP_INT_MAX);

    add_action('shutdown', static function () use (&$links, &$everything) {
        if (!$links && !$everything) {
            return;
        }
        $sites = [];
        foreach (array_keys($links + [home_url('/') => true]) as $link) {
            $parts = parse_url($link);
            if (isset($parts['host'])) {
                $sites[strtolower($parts['host'])][] = $parts['path'] ?? '/';
            }
        }
        foreach ($sites as $host => $paths) {
            $paths = array_values(array_unique($paths));
            // Past this many, looking for each costs more than building the pages again.
            $body = $everything || count($paths) > 200 ? ['host' => $host] : ['host' => $host, 'paths' => $paths];
            $body = json_encode($body);
            // The panel knows the account by the system user that calls. When it does not answer, the pages renew
            // themselves in time, and the visitor's request never waits for more than two seconds.
            $panel = @stream_socket_client('unix:///run/xpanel-api/xuapi.sock', $code, $why, 1);
            if (!$panel) {
                return;
            }
            stream_set_timeout($panel, 2);
            fwrite($panel, "POST /api/account/edge-cache/purge HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n"
                . 'Content-Length: ' . strlen($body) . "\r\nConnection: close\r\n\r\n" . $body);
            fgets($panel);
            fclose($panel);
        }
    }, PHP_INT_MAX);
})();
