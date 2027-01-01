// The installer cuts values at `=`, `|` and a backtick without a word, so it got a temporary password
// and a plain name; what the person chose is written here. It also renamed the administration folder
// to a name only it knows: the folder gets the name the panel shows.
$admin = array_values(array_filter(glob('*', GLOB_ONLYDIR), fn ($folder) => is_file("$folder/cron_currency_rates.php")));
count($admin) === 1 || xpanel_stop('the administration folder of PrestaShop was not found');
xpanel_move($admin[0], 'admin' . $app['secretShort']);
xpanel_remove('install');

require 'config/config.inc.php';
Validate::isAcceptablePasswordLength($app['adminPassword']) || xpanel_stop('PrestaShop takes a password of 8 to 72 characters');
$person = new Employee(1);
$person->setWsPasswd($app['adminPassword']);
Validate::isName($app['adminName']) && $person->firstname = Tools::ucfirst($app['adminName']);
$person->update() || xpanel_stop('the administrator could not be saved');

// A name of a shop takes none of these characters.
$name = trim(str_replace(['<', '>', '{', '}'], '', $app['title'])) ?: 'PrestaShop';
Configuration::updateGlobalValue('PS_SHOP_NAME', $name);
$shop = new Shop(1);
$shop->name = $name;
$shop->update() || xpanel_stop('the name of the shop could not be saved');
if (str_starts_with($app['url'], 'https://')) {
    Configuration::updateGlobalValue('PS_SSL_ENABLED', 1);
}
chmod('app/config/parameters.php', 0640);
xpanel_remove('var/cache/prod');
mkdir('var/cache/prod', 0755);
