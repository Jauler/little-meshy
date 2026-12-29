package lt.meshy.app

/** Rounded down, as in "3 min ago" */
fun ago(milliseconds: Long): String {
    val minutes = milliseconds / 60_000
    val hours = minutes / 60
    val days = hours / 24
    return when {
        // Also when the clock was set back
        minutes < 1 -> "just now"
        hours < 1 -> "$minutes min ago"
        days < 1 -> "$hours h ago"
        days == 1L -> "a day ago"
        else -> "$days days ago"
    }
}
