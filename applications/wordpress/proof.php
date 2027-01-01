<?php
$_SERVER['HTTP_HOST'] = 'shop.test';
$_SERVER['REQUEST_METHOD'] = 'GET';
require $app['folder'] . '/wp-load.php';
$user = wp_authenticate($app['adminName'], $app['adminPassword']);
is_wp_error($user) && xpanel_stop('the administrator cannot sign in: ' . $user->get_error_message());
get_option('blogname') === esc_html($app['title']) || xpanel_stop('the title is ' . get_option('blogname'));
if ($app['proof'] === 'write') {
    wp_insert_post(['post_title' => 'Kept', 'post_content' => 'kept words', 'post_status' => 'publish', 'post_author' => $user->ID], true);
    file_put_contents(WP_CONTENT_DIR . '/kept.txt', 'kept');
}
get_page_by_path('kept', OBJECT, 'post')?->post_content === 'kept words' || xpanel_stop('the post is not there');
is_file(WP_CONTENT_DIR . '/kept.txt') || xpanel_stop('the file is not there');
