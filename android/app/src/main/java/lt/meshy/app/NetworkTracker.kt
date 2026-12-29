package lt.meshy.app

/**
 * Tells real network changes apart from Android's many callbacks. Reconnecting for each of
 * them would interrupt connections for no reason.
 */
class NetworkTracker {
    /** IPv4 addresses, because the mesh doesn't use IPv6 */
    private val networks = HashMap<String, Set<String>>()

    /** Returns whether anything changed. */
    @Synchronized
    fun update(network: String, addresses: Set<String>): Boolean {
        if (addresses.isEmpty()) return lost(network)
        return networks.put(network, addresses) != addresses
    }

    @Synchronized
    fun lost(network: String): Boolean = networks.remove(network) != null
}
