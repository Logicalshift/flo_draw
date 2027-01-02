use super::canvas_renderer::*;
use super::tessellate_build_path::*;

use crate::fill_state::*;
use crate::layer_state::*;
use crate::layer_bounds::*;
use crate::render_entity::*;
use crate::renderer_layer::*;
use crate::stroke_settings::*;

use flo_canvas as canvas;
use flo_render as render;

use lyon::tessellation::{FillRule};

use std::mem;
use std::sync::*;

impl CanvasRenderer {
    ///
    /// Creates a new layer with the default properties
    ///
    pub (crate) fn create_default_layer() -> Layer {
        Layer {
            render_order:               vec![RenderEntity::SetTransform(canvas::Transform2D::identity())],
            state:                      LayerState {
                is_sprite:          false,
                modification_count: 0,
                fill_color:         FillState::Color(render::Rgba8([0, 0, 0, 255])),
                winding_rule:       FillRule::NonZero,
                stroke_settings:    StrokeSettings::new(),
                current_matrix:     canvas::Transform2D::identity(),
                sprite_matrix:      canvas::Transform2D::identity(),
                scale_factor:       0.002,                              // Canvas height of approximately 768 (1.0 will tessellate at far too fine a detail for these coordinate schemes, so we default to 0.002 as a safety net)
                base_scale_factor:  1.0,
                blend_mode:         canvas::BlendMode::SourceOver,
                restore_point:      None
            },
            bounds:                     LayerBounds::default(),
            stored_states:              vec![],
            commit_before_rendering:    false,
            commit_after_rendering:     false,
            blend_mode:                 canvas::BlendMode::SourceOver,
            alpha:                      1.0,
            following_layer:            None,
            layer_transform:            canvas::Transform2D::identity(),
        }
    }

    ///
    /// Clears the canvas entirely
    ///
    pub (super) fn tes_clear_canvas(&mut self, background: canvas::Color, path_state: &mut PathState) {
        //todo!("Stop any incoming tessellated data for this layer");
        //todo!("Mark vertex buffers as freed");

        *path_state = PathState::default();
        let core    = Arc::clone(&self.core);

        core.sync(|core| {
            // Release the textures
            let old_textures = mem::take(&mut core.canvas_textures);

            for (_canvas_id, render_id) in old_textures.into_iter() {
                let render_id = (&render_id).into();
                core.used_textures.get_mut(&render_id).map(|usage_count| *usage_count -= 1);
            }

            // Release the existing layers
            let old_layers = mem::take(&mut core.layers);

            for ((_, _), layer_id) in old_layers {
                let layer = core.release_layer_handle(layer_id);
                core.free_layer_entities(layer);
            }

            // Release the sprites
            let old_sprites = mem::take(&mut core.sprites);

            for (_sprite_id, layer_id) in old_sprites {
                let layer = core.release_layer_handle(layer_id);
                core.free_layer_entities(layer);
            }

            // Set the background colour for when we start rendering
            core.background_color   = Self::render_color(background);

            // Create a new default layer
            let layer0 = Self::create_default_layer();
            let layer0 = core.allocate_layer_handle(layer0);
            core.layers.insert((canvas::NamespaceId::default().local_id(), canvas::LayerId(0)), layer0);
            core.first_layer = layer0;

            self.current_layer      = layer0;
            self.current_sprite     = None;
            self.current_namespace  = canvas::NamespaceId::default().local_id();
        });

        self.active_transform   = canvas::Transform2D::identity();
    }

    ///
    /// Selects a particular layer for drawing
    /// Layer 0 is selected initially. Layers are drawn in order starting from 0.
    /// Layer IDs don't have to be sequential.
    ///
    pub (super) fn tes_layer(&mut self, layer_id: canvas::LayerId) {
        let namespace_id    = self.current_namespace;
        let current_layer   = self.current_layer;
        let core            = Arc::clone(&self.core);

        // Generate layers 
        core.sync(|core| {
            let layer_handle = core.handle_for_layer(namespace_id, layer_id, current_layer);

            self.current_layer  = layer_handle;
            self.current_sprite = None;
        });
    }

    ///
    /// Sets how a particular layer is blended with the underlying layer
    ///
    pub (super) fn tes_layer_blend(&mut self, layer_id: canvas::LayerId, blend_mode: canvas::BlendMode) {
        let namespace_id = self.current_namespace;

        self.core.sync(move |core| {
            if let Some(layer_handle) = core.layers.get(&(namespace_id, layer_id)) {
                // Fetch the layer
                let layer           = core.layer(*layer_handle);

                // Update the blend mode and set the layer's 'commit' mode
                layer.blend_mode    = blend_mode;
                if blend_mode != canvas::BlendMode::SourceOver {
                    // Need to commit before to stop whatever is under the layer from having the blend mode applied to it, and after to apply the blend mode
                    layer.commit_before_rendering   = true;
                    layer.commit_after_rendering    = true;
                }
            }
        });
    }

    ///
    /// Sets the alpha blend mode for a particular layer
    ///
    pub (super) fn tes_layer_alpha(&mut self, layer_id: canvas::LayerId, layer_alpha: f32) {
        let namespace_id = self.current_namespace;

        self.core.sync(move |core| {
            if let Some(layer_handle) = core.layers.get(&(namespace_id, layer_id)) {
                // Fetch the layer
                let layer           = core.layer(*layer_handle);

                let layer_alpha     = f32::max(0.0, f32::min(1.0, layer_alpha));

                // Update the alpha value and set the layer's 'commit' mode
                layer.alpha    = layer_alpha as _;
                if layer_alpha < 1.0 {
                    layer.commit_before_rendering   = true;
                    layer.commit_after_rendering    = true;
                }
            }
        });
    }

    ///
    /// Sets the transform to apply to the current layer when compositing it
    ///
    pub (super) fn tes_set_layer_transform(&mut self, layer_transform: canvas::Transform2D) {
        let active_transform    = self.active_transform;
        let current_layer       = self.current_layer;

        self.core.sync(move |core| {
            let layer = core.layer(current_layer);

            if let Some(inverse_transform) = active_transform.invert() {
                layer.layer_transform = active_transform * layer_transform * inverse_transform;
            }
        });
    }

    ///
    /// Clears the current layer
    ///
    pub (super) fn tes_clear_layer(&mut self, path_state: &mut PathState) {
        *path_state = PathState::default();

        self.core.sync(|core| {
            // Create a new layer
            let mut layer   = Self::create_default_layer();

            // Sprite layers act as if their transform is already set
            let old_layer   = core.layer(self.current_layer);
            if old_layer.state.is_sprite {
                layer.state.is_sprite   = true;
            }

            // Retain some properties from the old layer
            layer.state.modification_count  = old_layer.state.modification_count + 1;
            layer.state.base_scale_factor   = old_layer.state.base_scale_factor;
            layer.state.scale_factor        = old_layer.state.scale_factor;
            layer.following_layer           = old_layer.following_layer;

            // Swap into the layer list to replace the old one
            mem::swap(core.layer(self.current_layer), &mut layer);

            // Ensure the layer transform is up to date
            core.layer(self.current_layer).update_transform(&self.active_transform);

            // Free the data for the layer that we just replaced
            core.free_layer_entities(layer);
        });
    }

    ///
    /// Clears all of the layers (leaving sprites, textures, etc intact)
    ///
    pub (super) fn tes_clear_all_layers(&mut self, path_state: &mut PathState) {
        *path_state = PathState::default();

        self.core.sync(|core| {
            let handles = core.layers.values().copied().collect::<Vec<_>>();

            for handle in handles.into_iter() {
                // Sprite layers are left alone
                if core.layer(self.current_layer).state.is_sprite {
                    continue;
                }

                // Create a new layer
                let mut layer = Self::create_default_layer();
                let old_layer = core.layer(handle);

                // Retain some properties from the old layer
                layer.state.modification_count  = old_layer.state.modification_count + 1;
                layer.state.base_scale_factor   = old_layer.state.base_scale_factor;
                layer.state.scale_factor        = old_layer.state.scale_factor;
                layer.following_layer           = old_layer.following_layer;

                // Swap into the layer list to replace the old one
                mem::swap(core.layer(handle), &mut layer);

                // Free the data for the old layer
                core.free_layer_entities(layer);
            }
        });
    }

    ///
    /// Swaps the positions of two layers in the render order
    ///
    pub (super) fn tes_swap_layers(&mut self, layer1: canvas::LayerId, layer2: canvas::LayerId) {
        let namespace_id    = self.current_namespace;
        let current_layer   = self.current_layer;

        self.core.sync(move |core| {
            // Ensure both layers exist, then exchange their positions in the layer list
            let layer_handle_1 = core.handle_for_layer(namespace_id, layer1, current_layer);
            let layer_handle_2 = core.handle_for_layer(namespace_id, layer2, current_layer);

            core.swap_layer_handles(layer_handle_1, layer_handle_2);
        });
    }

    ///
    /// Changes the render order such that the specified layer is drawn before the current layer
    ///
    pub (super) fn tes_place_layer_before(&mut self, namespace: canvas::NamespaceId, moving_layer_id: canvas::LayerId) {
        let current_layer_handle    = self.current_layer;

        self.core.sync(|core| {
            let moving_layer_handle = core.handle_for_layer(namespace.local_id(), moving_layer_id, current_layer_handle);

            if moving_layer_handle == current_layer_handle {
                // Can't move a layer before itself
                return;
            }

            if core.layer_definitions[current_layer_handle.0 as usize].state.is_sprite || core.layer_definitions[moving_layer_handle.0 as usize].state.is_sprite {
                // Can't use sprites as layers
                return;
            }

            // Find the handle of the layer before the requested layer
            let mut before_moving_layer = None;
            let mut testing_layer       = Some(core.first_layer);

            while let Some(layer_handle) = testing_layer {
                let layer = &core.layer_definitions[layer_handle.0 as usize];

                // If the following layer is the layer that's moving
                if layer.following_layer == Some(moving_layer_handle) {
                    before_moving_layer = Some(layer_handle);
                }

                testing_layer = layer.following_layer;
            }

            // Remove the 'moving' layer from the list
            let after_moving_layer = core.layer_definitions[moving_layer_handle.0 as usize].following_layer;

            if let Some(before_moving_layer) = before_moving_layer {
                // Remove the 'moving' layer from the list
                core.layer_definitions[before_moving_layer.0 as usize].following_layer = after_moving_layer;
            } else {
                // The layer being moved is the first layer: we need 'first_layer' to be a layer handle for this to work
                core.first_layer = after_moving_layer.expect("There should always be two layers when moving layers around, so we're expecting the first layer to be followed by a second one");
            }

            // The current layer will follow the layer that we're moving
            core.layer_definitions[moving_layer_handle.0 as usize].following_layer = Some(current_layer_handle);

            // Find the layer before the active layer
            let mut before_active_layer = None;
            let mut testing_layer       = Some(core.first_layer);

            while let Some(layer_handle) = testing_layer {
                let layer = &core.layer_definitions[layer_handle.0 as usize];

                // If the following layer is the layer that's moving
                if layer.following_layer == Some(current_layer_handle) {
                    before_active_layer = Some(layer_handle);
                }

                testing_layer = layer.following_layer;
            }

            if let Some(before_active_layer) = before_active_layer {
                // Add the moved layer before the active layer
                core.layer_definitions[before_active_layer.0 as usize].following_layer = Some(moving_layer_handle);
            } else {
                // Moving layer becomes the first layer in the list
                core.first_layer = moving_layer_handle;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn select_layer(renderer: &mut CanvasRenderer, namespace: canvas::NamespaceId, layer_id: u64) {
        renderer.tes_namespace(namespace);
        renderer.tes_layer(canvas::LayerId(layer_id));
    }

    fn assert_layer_order(renderer: &CanvasRenderer, expected: &[(canvas::NamespaceId, u64)]) {
        let actual = renderer.core.sync(|core| {
            let layer_ids = core.layers.iter()
                .map(|((namespace, layer_id), handle)| (*handle, (*namespace, *layer_id)))
                .collect::<HashMap<_, _>>();

            let mut actual         = vec![];
            let mut layer_handle   = Some(core.first_layer);

            while let Some(handle) = layer_handle {
                let (namespace, layer_id) = layer_ids.get(&handle).expect("ordered layer should have a namespace and ID");
                actual.push((*namespace, layer_id.0));
                layer_handle = core.layer_readonly(handle).following_layer;
            }

            actual
        });

        let expected = expected.iter()
            .map(|(namespace, layer_id)| (namespace.local_id(), *layer_id))
            .collect::<Vec<_>>();

        assert_eq!(actual, expected);
    }

    #[test]
    fn namespace_layers_are_kept_together_in_id_order() {
        let default_ns  = canvas::NamespaceId::default();
        let ns_a        = canvas::NamespaceId::new();
        let ns_b        = canvas::NamespaceId::new();
        let mut renderer = CanvasRenderer::new();

        select_layer(&mut renderer, ns_a, 0);
        select_layer(&mut renderer, ns_a, 2);
        select_layer(&mut renderer, ns_a, 0);
        select_layer(&mut renderer, ns_b, 0);
        select_layer(&mut renderer, ns_a, 1);

        assert_layer_order(&renderer, &[
            (default_ns, 0),
            (ns_a, 0),
            (ns_b, 0),
            (ns_a, 1),
            (ns_a, 2),
        ]);
    }

    #[test]
    fn lower_layer_can_be_inserted_at_the_bottom() {
        let default_ns  = canvas::NamespaceId::default();
        let ns          = canvas::NamespaceId::new();
        let mut renderer = CanvasRenderer::new();

        select_layer(&mut renderer, ns, 5);
        select_layer(&mut renderer, default_ns, 0);
        renderer.tes_place_layer_before(ns, canvas::LayerId(5));

        renderer.tes_namespace(ns);
        renderer.tes_layer(canvas::LayerId(0));

        assert_layer_order(&renderer, &[
            (ns, 0),
            (ns, 5),
            (default_ns, 0),
        ]);
    }

    #[test]
    fn new_namespace_layer_after_a_sprite_is_appended() {
        let default_ns  = canvas::NamespaceId::default();
        let ns_a        = canvas::NamespaceId::new();
        let ns_b        = canvas::NamespaceId::new();
        let mut renderer = CanvasRenderer::new();

        select_layer(&mut renderer, ns_a, 0);
        renderer.tes_sprite(ns_a.local_id(), canvas::SpriteId(1));
        select_layer(&mut renderer, ns_b, 0);

        assert_layer_order(&renderer, &[
            (default_ns, 0),
            (ns_a, 0),
            (ns_b, 0),
        ]);
    }

    #[test]
    fn swap_layers_exchanges_positions_without_exchanging_contents() {
        let default_ns  = canvas::NamespaceId::default();
        let other_ns    = canvas::NamespaceId::new();
        let mut renderer = CanvasRenderer::new();

        select_layer(&mut renderer, default_ns, 0);
        select_layer(&mut renderer, default_ns, 2);
        select_layer(&mut renderer, default_ns, 5);
        select_layer(&mut renderer, default_ns, 2);
        select_layer(&mut renderer, other_ns, 0);

        renderer.tes_namespace(default_ns);
        renderer.tes_layer_alpha(canvas::LayerId(0), 0.25);
        renderer.tes_layer_alpha(canvas::LayerId(5), 0.75);
        renderer.tes_swap_layers(canvas::LayerId(0), canvas::LayerId(5));

        assert_layer_order(&renderer, &[
            (default_ns, 5),
            (default_ns, 2),
            (other_ns, 0),
            (default_ns, 0),
        ]);

        let (alpha_0, alpha_5) = renderer.core.sync(|core| {
            let handle_0 = core.layers[&(default_ns.local_id(), canvas::LayerId(0))];
            let handle_5 = core.layers[&(default_ns.local_id(), canvas::LayerId(5))];
            (core.layer_readonly(handle_0).alpha, core.layer_readonly(handle_5).alpha)
        });

        assert_eq!(alpha_0, 0.25);
        assert_eq!(alpha_5, 0.75);
    }
}
