// The update as the maker does it: its own update module, from its command line. The panel has already
// unpacked and checked the release, so the module starts after its own download and unpacking.
// https://devdocs.prestashop-project.org/9/basics/keeping-up-to-date/update/update-from-the-cli/
$admin = array_values(array_filter(glob('*', GLOB_ONLYDIR), fn ($folder) => is_file("$folder/cron_currency_rates.php")));
count($admin) === 1 || xpanel_stop('the administration folder of PrestaShop was not found');
$admin = $admin[0];
$work = "$admin/autoupgrade";

// What an earlier update left would be taken for this one; the backups a person made there stay.
$clean = function () use ($work): void {
    foreach (is_dir($work) ? array_diff(scandir($work), ['.', '..', 'backup', 'index.php']) : [] as $left) {
        xpanel_remove("$work/$left");
    }
};
$clean();
$had = is_dir('modules/autoupgrade');
xpanel_remove('modules/autoupgrade');
xpanel_move("{$app['new']}/modules/autoupgrade", 'modules/autoupgrade');

// The module reads the version from an archive and the files of the release from a list of checksums.
is_dir("$work/download") || mkdir("$work/download", 0755, true) || xpanel_stop("$work could not be written");
foreach (['prestashop.zip' => ['install/install_version.php', "{$app['new']}/install/install_version.php"], 'release.zip' => ['prestashop.zip', "$work/download/prestashop.zip"]] as $archive => [$name, $file]) {
    $zip = new ZipArchive();
    $zip->open("$work/download/$archive", ZipArchive::CREATE) === true && $zip->addFile($file, $name) && $zip->close() || xpanel_stop("$archive could not be written");
}
unlink("$work/download/prestashop.zip");
$list = new XMLWriter();
$list->openUri("$work/download/release.xml");
$list->startDocument('1.0', 'UTF-8');
$list->startElement('checksum_list');
$list->startElement('ps_root_dir');
$list->writeAttribute('version', $app['version']);
$walk = function (string $folder) use (&$walk, $list): void {
    foreach (array_diff(scandir($folder), ['.', '..']) as $name) {
        $inside = is_dir("$folder/$name");
        $list->startElement($inside ? 'dir' : 'md5file');
        $list->writeAttribute('name', $name);
        $inside ? $walk("$folder/$name") : $list->text(md5_file("$folder/$name"));
        $list->endElement();
    }
};
$walk($app['new']);
$list->endDocument();
$list->flush();

$module = function (string $command, string ...$more) use ($app, $admin): array {
    $program = proc_open(
        [$app['php'], '-d', 'memory_limit=512M', 'modules/autoupgrade/bin/console', $command, $admin, '--channel=local', '--zip=release.zip', '--xml=release.xml', '--no-ansi', ...$more],
        [['file', '/dev/null', 'r'], ['pipe', 'w'], ['redirect', 1]],
        $pipes,
        $app['folder'],
        // Nothing about the shop goes to the maker's statistics, and the command line counts as the server itself.
        ['PS_URL_TRACKING' => '0', 'REMOTE_ADDR' => '127.0.0.1'] + getenv(),
    ) ?: xpanel_stop('PHP could not be started');
    $said = str_replace($admin, 'admin', stream_get_contents($pipes[1]));
    return [proc_close($program), $said];
};
[$failed, $said] = $module('update:check-requirements');
if ($failed) {
    $had || xpanel_remove('modules/autoupgrade');
    $clean();
    preg_match_all('/✘\s*(.+)/u', $said, $reasons);
    xpanel_stop('PrestaShop cannot be updated: ' . (implode(' ', $reasons[1]) ?: substr($said, -1500)));
}

// Visitors see the maintenance page meanwhile. Every shop gets its own setting back.
$base = (require 'app/config/parameters.php')['parameters'];
$sql = new PDO("mysql:host={$base['database_host']};port=" . ($base['database_port'] ?: 3306) . ";dbname={$base['database_name']}", $base['database_user'], $base['database_password']);
$settings = "`{$base['database_prefix']}configuration`";
$open = $sql->query("select id_configuration, value from $settings where name = 'PS_SHOP_ENABLE'")->fetchAll(PDO::FETCH_KEY_PAIR);
$sql->exec("update $settings set value = '0' where name = 'PS_SHOP_ENABLE'");
unset($sql);

xpanel_remove("$work/tmp/files"); // the check made it, empty
xpanel_move($app['new'], "$work/tmp/files");
// The module would uninstall, with their data, the added modules it finds no new version for. Its option
// against that counts only in the part skipped here; a list that is there already, and empty, does the same.
file_put_contents("$work/modulesToUninstall.list", base64_encode(serialize(['backlog' => [], 'initialTotal' => 0])));
$next = 'DownloadModules';
do {
    // Each call ends where new files need a new process, and names the step to go on with.
    [$failed, $said] = $module('update:start', '--no-chain', '--regenerate-email-templates=0', "--action=$next");
    fwrite(STDOUT, $said);
    $failed && xpanel_stop("the update of PrestaShop stopped at $next: " . substr($said, -2500));
    $before = $next;
    $next = preg_match_all('/ --action=(\w+)/', $said, $named) ? end($named[1]) : null;
    $next === $before && xpanel_stop("the update of PrestaShop does not get past $next");
} while ($next);

$sql = new PDO("mysql:host={$base['database_host']};port=" . ($base['database_port'] ?: 3306) . ";dbname={$base['database_name']}", $base['database_user'], $base['database_password']);
$now = $sql->query("select value from $settings where name = 'PS_VERSION_DB'")->fetchColumn();
$now === $app['version'] || xpanel_stop("the database of PrestaShop is of version $now after the update, not {$app['version']}");
$back = $sql->prepare("update $settings set value = ? where id_configuration = ?");
foreach ($open as $id => $value) {
    $back->execute([$value, $id]);
}
$had || xpanel_remove('modules/autoupgrade');
$clean();
