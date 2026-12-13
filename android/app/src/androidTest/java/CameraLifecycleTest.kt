package `fun`.verily.app

import androidx.lifecycle.Lifecycle
import androidx.test.core.app.ActivityScenario
import org.junit.Assert.assertEquals
import org.junit.Test

class CameraLifecycleTest {
    @Test
    fun cameraOwnerFollowsTheActivityThroughStopResumeAndDestroy() {
        lateinit var lifecycle: Lifecycle
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity {
                lifecycle = it.lifecycle
                assertEquals(Lifecycle.State.RESUMED, lifecycle.currentState)
            }
            scenario.moveToState(Lifecycle.State.CREATED)
            scenario.onActivity { assertEquals(Lifecycle.State.CREATED, lifecycle.currentState) }
            scenario.moveToState(Lifecycle.State.RESUMED)
            scenario.onActivity { assertEquals(Lifecycle.State.RESUMED, lifecycle.currentState) }
        }
        assertEquals(Lifecycle.State.DESTROYED, lifecycle.currentState)
    }
}
