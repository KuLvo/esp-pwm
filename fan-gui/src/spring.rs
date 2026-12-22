use std::f32::consts::PI;

/// Apple-style spring parameterized by `damping_ratio` and `response` (seconds).
/// - `damping_ratio = 1.0`: critically damped (no overshoot, default UI).
/// - `damping_ratio ~ 0.8`: slight physical bounce for momentum-driven interactions.
#[derive(Debug, Clone)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    pub damping_ratio: f32,
    pub response: f32,
}

impl Spring {
    pub fn new(initial: f32, damping_ratio: f32, response: f32) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            damping_ratio,
            response,
        }
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    /// Advance the spring by `dt` seconds. Returns `true` if still in motion.
    pub fn step(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0005, 0.05);
        let omega = 2.0 * PI / self.response.max(0.05);
        let stiffness = omega * omega;
        let damping = 2.0 * self.damping_ratio * omega;

        // Semi-implicit Euler with sub-stepping for rock-solid stability
        let substeps = 4;
        let h = dt / substeps as f32;
        for _ in 0..substeps {
            let force = -stiffness * (self.value - self.target) - damping * self.velocity;
            self.velocity += force * h;
            self.value += self.velocity * h;
        }

        let settled = (self.value - self.target).abs() < 0.0008 && self.velocity.abs() < 0.002;
        if settled {
            self.value = self.target;
            self.velocity = 0.0;
        }
        !settled
    }

    #[allow(dead_code)]
    pub fn is_moving(&self) -> bool {
        (self.value - self.target).abs() >= 0.0008 || self.velocity.abs() >= 0.002
    }
}

/// Apple's rubber-banding curve for soft boundary resistance.
pub fn rubberband(overshoot: f32, dimension: f32, constant: f32) -> f32 {
    if dimension <= 0.0 {
        return 0.0;
    }
    (overshoot * dimension * constant) / (dimension + constant * overshoot.abs())
}
