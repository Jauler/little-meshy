package lt.meshy.app

private const val MAX_NAME = 63

/** Suggests a node name, which only has lowercase letters, digits and dashes. */
fun nodeName(model: String): String = model.lowercase()
    .replace(Regex("[^a-z0-9]+"), "-").trim('-')
    .take(MAX_NAME).trimEnd('-')
    .ifEmpty { "phone" }
