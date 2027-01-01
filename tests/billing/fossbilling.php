<?php

/**
 * A stand-in for FOSSBilling: the classes a server manager is written against, as its documentation
 * gives them. `php fossbilling.php FOLDER CALLS` runs `[[method, account, argument], …]` on one
 * manager and prints what each answered, with the lines of the log.
 */

class Server_Exception extends Exception
{
}

class Box_Log
{
    public array $lines = [];

    public function info(string $line): void
    {
        $this->lines[] = $line;
    }
}

/** The records a manager reads and writes through `getName()` and `setName()`. */
abstract class Fields
{
    public function __construct(public array $values = [])
    {
    }

    public function __call(string $name, array $given)
    {
        $field = lcfirst(substr($name, 3));
        if (str_starts_with($name, 'set')) {
            $this->values[$field] = $given[0];
            return $this;
        }
        return $this->values[$field] ?? null;
    }
}

class Server_Account extends Fields
{
}

class Server_Client extends Fields
{
}

class Server_Package extends Fields
{
}

abstract class Server_Manager
{
    protected array $_config = ['host' => null, 'port' => null, 'accesshash' => null, 'secure' => false];
    private ?Box_Log $log = null;

    public function __construct(array $options)
    {
        $this->_config = $options + $this->_config;
    }

    public function setLog(Box_Log $log): static
    {
        $this->log = $log;
        return $this;
    }

    public function getLog(): ?Box_Log
    {
        return $this->log;
    }

    abstract public function getLoginUrl(?Server_Account $account);

    abstract public function getResellerLoginUrl(?Server_Account $account);

    abstract public function testConnection();

    abstract public function createAccount(Server_Account $account);

    abstract public function synchronizeAccount(Server_Account $account);

    abstract public function suspendAccount(Server_Account $account);

    abstract public function unsuspendAccount(Server_Account $account);

    abstract public function cancelAccount(Server_Account $account);

    abstract public function changeAccountPassword(Server_Account $account, string $newPassword);

    abstract public function changeAccountUsername(Server_Account $account, string $newUsername);

    abstract public function changeAccountDomain(Server_Account $account, string $newDomain);

    abstract public function changeAccountIp(Server_Account $account, string $newIp);

    abstract public function changeAccountPackage(Server_Account $account, Server_Package $package);
}

[, $folder, $given] = $argv;
$given = json_decode($given, true);
eval('namespace FOSSBilling; class Version { const VERSION = ' . var_export($given['version'] ?? '0.8.9', true) . '; }');
$_COOKIE = ['fossbilling_locale' => $given['locale'] ?? 'en_US'];
require "$folder/library/Server/Manager/Xpanel.php";

$manager = new Server_Manager_Xpanel($given['server']);
$manager->setLog($log = new Box_Log());
$answers = [];
foreach ($given['calls'] as [$method, $account, $argument]) {
    if (is_array($account)) {
        $account['client'] = new Server_Client(['email' => 'owner@shopco.example.com']);
        $account['package'] = new Server_Package(['name' => $account['package'] ?? 'Business']);
        $account = new Server_Account($account);
    }
    if (is_array($argument)) {
        $argument = new Server_Package($argument);
    }
    try {
        $takes = (new ReflectionMethod($manager, $method))->getNumberOfParameters();
        $said = $manager->$method(...array_slice([$account, $argument], 0, $takes));
        if ($said instanceof Server_Account) {
            $said = array_diff_key($said->values, ['client' => 0, 'package' => 0]);
        }
        $answers[] = $said;
    } catch (Server_Exception $e) {
        $answers[] = ['error' => $e->getMessage()];
    }
}
echo json_encode(['answers' => $answers, 'log' => $log->lines, 'form' => Server_Manager_Xpanel::getForm()]);
