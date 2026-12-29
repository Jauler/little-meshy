package lt.meshy.app

import android.content.Context
import android.graphics.Canvas
import android.graphics.DashPathEffect
import android.graphics.Paint
import android.util.AttributeSet
import android.view.View
import kotlin.math.min

/** The mesh of the app's icon. The device at the top is this phone. */
class MeshPicture(context: Context, attributes: AttributeSet) : View(context, attributes) {
    enum class Links { NONE, DASHED, SOLID }

    private var links = Links.NONE
    private val line = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        strokeWidth = 6f
    }
    private val dashed = Paint(line).apply { pathEffect = DashPathEffect(floatArrayOf(9f, 9f), 0f) }
    private val device = Paint(Paint.ANTI_ALIAS_FLAG)
    private val ring = Paint(line).apply { strokeWidth = 5f }

    fun show(links: Links, color: Int) {
        this.links = links
        for (paint in listOf(line, dashed, device, ring)) paint.color = color
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        val scale = min(min(width / WIDTH, height / HEIGHT), MAX_SCALE * resources.displayMetrics.density)
        canvas.translate((width - WIDTH * scale) / 2, (height - HEIGHT * scale) / 2)
        canvas.scale(scale, scale)
        canvas.drawLine(LEFT, BOTTOM, RIGHT, BOTTOM, line)
        if (links != Links.NONE) {
            val paint = if (links == Links.SOLID) line else dashed
            // Not up to the middle, because the ring is empty inside
            for (x in listOf(LEFT, RIGHT)) {
                canvas.drawLine(x, BOTTOM, MIDDLE + (x - MIDDLE) * GAP, TOP + (BOTTOM - TOP) * GAP, paint)
            }
        }
        canvas.drawCircle(LEFT, BOTTOM, RADIUS, device)
        canvas.drawCircle(RIGHT, BOTTOM, RADIUS, device)
        if (links == Links.SOLID) canvas.drawCircle(MIDDLE, TOP, RADIUS, device)
        else canvas.drawCircle(MIDDLE, TOP, RADIUS - ring.strokeWidth / 2, ring)
    }

    private companion object {
        const val WIDTH = 108f
        const val HEIGHT = 102f
        const val MAX_SCALE = 2f
        const val LEFT = 17f
        const val RIGHT = 91f
        const val MIDDLE = 54f
        const val TOP = 17f
        const val BOTTOM = 85f
        const val RADIUS = 16f
        const val GAP = 0.18f
    }
}
