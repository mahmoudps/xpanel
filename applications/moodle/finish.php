<?php
// Moodle's newer pages have addresses without a file, which `r.php` answers. Until the web server
// sends them there, its own checks report an error to the administrator.
file_put_contents('public/.htaccess', <<<TEXT
    RewriteEngine On
    RewriteBase {$app['path']}/
    RewriteCond %{REQUEST_FILENAME} !-f
    RewriteCond %{REQUEST_FILENAME} !-d
    RewriteRule ^ r.php [L]

    TEXT) !== false || xpanel_stop('public/.htaccess could not be written');
$text = str_replace("\nrequire_once(", "\n\$CFG->routerconfigured = true;\n\nrequire_once(", file_get_contents('config.php'), $found);
$found === 1 && file_put_contents('config.php', $text) !== false || xpanel_stop('config.php could not be completed');

// It asks for room for 5000 form fields, which PHP does not give by itself; its long forms lose what is above.
file_put_contents('public/.user.ini', "max_input_vars = 5000\n") !== false || xpanel_stop('public/.user.ini could not be written');
